//! Find controllers and what they can do, from sysfs alone. Nothing is opened on a device.

use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use hid_topology::{HidrawInfo, Kind, Reports, inspect_hidraw, read_descriptor, report_lengths};

/// Bus, vendor and product of a HID device, as the kernel reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HidId {
    pub bus: u16,
    pub vendor: u32,
    pub product: u32,
}

/// A raw HID node that belongs to a controller.
#[derive(Debug, Clone)]
pub struct Channel {
    pub node: PathBuf,
    pub id: Option<HidId>,
    pub info: HidrawInfo,
    /// Readable and writable by the current user.
    pub usable: bool,
}

impl Channel {
    /// The reports this channel declares, each with its id and length, read from sysfs.
    /// `None` when they cannot be read or make no sense. A writer checks what it is about
    /// to send against this before the first report, so that nothing goes to a channel
    /// that never said it takes it.
    pub fn declares(&self) -> Option<Reports> {
        report_lengths(&read_descriptor(&self.info.hid_dir).ok()?).ok()
    }

    /// What the interface carries, in words.
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for top in &self.info.own {
            let text = match top.kind() {
                Kind::Controller => "game input".to_string(),
                Kind::Vendor => format!("vendor-defined (page {:04x}, usage {:02x})", top.page, top.usage),
                Kind::Other => "keyboard, mouse or other input".to_string(),
            };
            if !parts.contains(&text) {
                parts.push(text);
            }
        }
        if parts.is_empty() { "nothing declared".to_string() } else { parts.join(" + ") }
    }
}

/// Force-feedback effect bits of the kernel's input layer (`linux/input.h`). They are part of
/// the kernel interface and the same for every device.
pub mod ff {
    pub const RUMBLE: usize = 0x50;
    pub const PERIODIC: usize = 0x51;
    pub const CONSTANT: usize = 0x52;
    pub const SPRING: usize = 0x53;
    pub const FRICTION: usize = 0x54;
    pub const DAMPER: usize = 0x55;
    pub const INERTIA: usize = 0x56;
    pub const RAMP: usize = 0x57;
    pub const GAIN: usize = 0x60;
    pub const AUTOCENTER: usize = 0x61;

    pub const NAMES: [(usize, &str); 10] = [
        (RUMBLE, "rumble"),
        (PERIODIC, "periodic"),
        (CONSTANT, "constant force"),
        (SPRING, "spring"),
        (FRICTION, "friction"),
        (DAMPER, "damper"),
        (INERTIA, "inertia"),
        (RAMP, "ramp"),
        (GAIN, "gain"),
        (AUTOCENTER, "autocenter"),
    ];
}

/// The force-feedback capabilities of an input device.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FfCaps {
    /// Bitmap words, least significant first.
    words: Vec<u64>,
}

impl FfCaps {
    /// Parse the `capabilities/ff` attribute: hexadecimal words, most significant first.
    pub fn parse(text: &str) -> FfCaps {
        let mut words: Vec<u64> =
            text.split_whitespace().filter_map(|w| u64::from_str_radix(w, 16).ok()).collect();
        words.reverse();
        FfCaps { words }
    }

    pub fn has(&self, bit: usize) -> bool {
        // The kernel prints the bitmap in words of its own `long`.
        let per = usize::BITS as usize;
        self.words.get(bit / per).is_some_and(|w| w >> (bit % per) & 1 == 1)
    }

    pub fn any(&self) -> bool {
        self.words.iter().any(|w| *w != 0)
    }

    pub fn names(&self) -> Vec<&'static str> {
        ff::NAMES.iter().filter(|(bit, _)| self.has(*bit)).map(|(_, name)| *name).collect()
    }
}

/// What a stand-in of this program says about where it is plugged in. A controller that says
/// this is not a controller: it is this program, standing in front of one.
pub const STAND_IN_PHYS: &str = "pad-haptics stand-in";

/// Whether the HID device at `dir` is a stand-in of this program, by what its uevent says.
fn is_stand_in(uevent: &str) -> bool {
    uevent.lines().any(|line| line.strip_prefix("HID_PHYS=") == Some(STAND_IN_PHYS))
}

/// An input device with force feedback.
#[derive(Debug, Clone)]
pub struct ForceFeedback {
    pub node: PathBuf,
    pub name: String,
    pub caps: FfCaps,
    pub usable: bool,
}

/// One physical controller: everything that hangs off the same USB or HID device.
#[derive(Debug, Clone)]
pub struct Pad {
    /// The sysfs directory all parts have in common.
    pub key: PathBuf,
    pub name: String,
    pub ff: Vec<ForceFeedback>,
    pub channels: Vec<Channel>,
}

fn read_trimmed(path: &Path) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_string())
}

/// Entries of a sysfs class directory whose name starts with `prefix`, in numeric order.
fn class_entries(class: &str, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(class) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let number = name.strip_prefix(prefix)?.parse().ok()?;
            Some((number, e.path()))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, path)| path).collect()
}

/// Whether the current user may open `node` for reading and writing.
pub fn usable(node: &Path) -> bool {
    let Ok(path) = CString::new(node.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a valid NUL-terminated string for the duration of the call.
    unsafe { libc::access(path.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
}

/// The directory that stands for the physical device: the USB device, else the HID device.
fn physical_key(sys_dir: &Path) -> PathBuf {
    let ancestors: Vec<&Path> = sys_dir.ancestors().collect();
    ancestors
        .iter()
        .find(|d| d.join("idVendor").is_file())
        .or_else(|| ancestors.iter().find(|d| d.join("report_descriptor").is_file()))
        .map_or_else(|| sys_dir.to_path_buf(), |d| d.to_path_buf())
}

/// Parse `HID_ID=0003:00001234:00005678` and `HID_NAME=...` out of a HID device's uevent.
fn hid_identity(hid_dir: &Path) -> (Option<HidId>, Option<String>) {
    let Ok(text) = fs::read_to_string(hid_dir.join("uevent")) else {
        return (None, None);
    };
    let mut id = None;
    let mut name = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("HID_ID=") {
            let mut parts = value.split(':');
            let mut next = || u32::from_str_radix(parts.next()?, 16).ok();
            if let (Some(bus), Some(vendor), Some(product)) = (next(), next(), next()) {
                id = Some(HidId { bus: bus as u16, vendor, product });
            }
        } else if let Some(value) = line.strip_prefix("HID_NAME=") {
            name = Some(value.to_string());
        }
    }
    (id, name)
}

/// A name for the physical device: what the USB device says about itself, else `fallback`.
fn pad_name(key: &Path, fallback: &str) -> String {
    let maker = read_trimmed(&key.join("manufacturer"));
    let product = read_trimmed(&key.join("product"));
    match (maker, product) {
        (Some(m), Some(p)) if !p.starts_with(&m) => format!("{m} {p}"),
        (_, Some(p)) => p,
        _ => fallback.to_string(),
    }
}

/// Every controller the system knows: devices with force feedback and devices that declare
/// game input, each with its raw HID channels.
pub fn pads() -> Vec<Pad> {
    let mut pads: Vec<Pad> = Vec::new();
    let slot = |pads: &mut Vec<Pad>, key: PathBuf, fallback: &str| -> usize {
        match pads.iter().position(|p| p.key == key) {
            Some(i) => i,
            None => {
                let name = pad_name(&key, fallback);
                pads.push(Pad { key, name, ff: Vec::new(), channels: Vec::new() });
                pads.len() - 1
            }
        }
    };

    for entry in class_entries("/sys/class/input", "event") {
        let Some(caps) = read_trimmed(&entry.join("device/capabilities/ff")).map(|t| FfCaps::parse(&t))
        else {
            continue;
        };
        if !caps.any() {
            continue;
        }
        let Ok(input_dir) = fs::canonicalize(entry.join("device")) else {
            continue;
        };
        let Some(file) = entry.file_name() else {
            continue;
        };
        let node = Path::new("/dev/input").join(file);
        let name = read_trimmed(&input_dir.join("name")).unwrap_or_default();
        let i = slot(&mut pads, physical_key(&input_dir), &name);
        pads[i].ff.push(ForceFeedback { usable: usable(&node), node, name, caps });
    }

    for entry in class_entries("/sys/class/hidraw", "hidraw") {
        let Ok(info) = inspect_hidraw(&entry) else {
            continue;
        };
        let key = info.usb_device.clone().unwrap_or_else(|| info.hid_dir.clone());
        let is_pad = pads.iter().any(|p| p.key == key)
            || info.own.iter().any(|t| t.kind() == Kind::Controller)
            || info.siblings.iter().any(|s| s.is_controller());
        if !is_pad {
            continue;
        }
        let Some(file) = entry.file_name() else {
            continue;
        };
        let node = Path::new("/dev").join(file);
        let (id, hid_name) = hid_identity(&info.hid_dir);
        let i = slot(&mut pads, key, &hid_name.unwrap_or_default());
        pads[i].channels.push(Channel { usable: usable(&node), node, id, info });
    }
    // A stand-in is driven by nobody: what is asked of it is played on the controller it
    // stands in front of.
    pads.retain(|pad| !fs::read_to_string(pad.key.join("uevent")).is_ok_and(|uevent| is_stand_in(&uevent)));
    pads
}

#[cfg(test)]
pub(crate) mod tests {
    use hid_topology::TopLevel;

    use super::*;

    #[test]
    fn parses_force_feedback_bitmaps() {
        // A memoryless rumble pad: rumble, periodic, three waveforms and gain.
        let caps = FfCaps::parse("107030000 0\n");
        assert!(caps.has(ff::RUMBLE));
        assert!(caps.has(ff::PERIODIC));
        assert!(caps.has(ff::GAIN));
        assert!(!caps.has(ff::CONSTANT));
        assert!(!caps.has(ff::AUTOCENTER));
        assert_eq!(caps.names(), ["rumble", "periodic", "gain"]);

        // A wheel: constant force, spring, damper, gain and autocenter.
        let wheel = FfCaps::parse("3002c0000 0");
        assert_eq!(wheel.names(), ["constant force", "spring", "damper", "gain", "autocenter"]);
        assert!(!wheel.has(ff::RUMBLE));

        let none = FfCaps::parse("0");
        assert!(!none.any());
        assert!(none.names().is_empty());
        assert!(!FfCaps::parse("").any());
        assert!(!FfCaps::parse("0").has(4096));
    }

    /// A raw channel that is not there, whose device declares `descriptor`. For tests of
    /// what a rig does before it writes its first report. The directory that is returned
    /// with it is the caller's to remove.
    pub(crate) fn declaring(
        tag: &str,
        id: HidId,
        own: Vec<TopLevel>,
        descriptor: &[u8],
    ) -> (Channel, PathBuf) {
        let root = std::env::temp_dir().join(format!("pad-haptics-declares-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("report_descriptor"), descriptor).unwrap();
        let channel = Channel {
            node: root.join("no-such-node"),
            id: Some(id),
            info: HidrawInfo {
                hid_dir: root.clone(),
                own,
                usb_device: None,
                siblings: Vec::new(),
                unsettled: 0,
            },
            usable: true,
        };
        (channel, root)
    }

    #[test]
    fn what_a_channel_declares_is_read_from_its_device() {
        let id = HidId { bus: 3, vendor: 0x1234, product: 0x5678 };
        // One report of three bytes in, under the id 7.
        let (channel, root) =
            declaring("read", id, Vec::new(), &[0x85, 0x07, 0x75, 0x08, 0x95, 0x03, 0x81, 0x02]);
        assert_eq!(channel.declares().map(|reports| reports.input), Some(vec![(7, 3)]));
        // A descriptor that breaks off, and a device that is gone.
        fs::write(root.join("report_descriptor"), [0x75]).unwrap();
        assert_eq!(channel.declares(), None);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(channel.declares(), None);
    }

    #[test]
    fn a_stand_in_of_this_program_is_told_from_a_controller() {
        let own = format!("DRIVER=playstation\nHID_ID=0003:0000054C:00000CE6\nHID_PHYS={STAND_IN_PHYS}\n");
        assert!(is_stand_in(&own));
        // A controller on a cable, and one that another program made.
        assert!(!is_stand_in("DRIVER=playstation\nHID_PHYS=usb-0000:00:14.0-1/input3\nHID_UNIQ=aa:bb\n"));
        assert!(!is_stand_in("HID_NAME=pad-haptics stand-in\nHID_PHYS=\n"));
        assert!(!is_stand_in(&format!("HID_PHYS={STAND_IN_PHYS} two\n")));
    }

    #[test]
    fn finds_the_physical_device() {
        let root = std::env::temp_dir().join(format!("pad-haptics-discover-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let usb = root.join("usb3/3-1");
        let hid = usb.join("3-1:1.4/0003:1234:5678.0001");
        let input = usb.join("3-1:1.0/input/input30");
        fs::create_dir_all(&hid).unwrap();
        fs::create_dir_all(&input).unwrap();
        fs::write(usb.join("idVendor"), "1234\n").unwrap();
        fs::write(usb.join("manufacturer"), "ACME\n").unwrap();
        fs::write(usb.join("product"), "Pad 9\n").unwrap();
        fs::write(hid.join("report_descriptor"), [0u8; 4]).unwrap();
        fs::write(
            hid.join("uevent"),
            "DRIVER=hid-generic\nHID_ID=0003:00001234:00005678\nHID_NAME=ACME Pad 9\n",
        )
        .unwrap();

        assert_eq!(physical_key(&input), usb);
        assert_eq!(physical_key(&hid), usb);
        assert_eq!(pad_name(&usb, "x"), "ACME Pad 9");
        let (id, name) = hid_identity(&hid);
        assert_eq!(id, Some(HidId { bus: 3, vendor: 0x1234, product: 0x5678 }));
        assert_eq!(name.as_deref(), Some("ACME Pad 9"));

        // A Bluetooth pad has no USB device above it: the HID device is the anchor.
        let bt = root.join("virtual/misc/uhid/0005:1234:9999.0002");
        fs::create_dir_all(bt.join("input/input40")).unwrap();
        fs::write(bt.join("report_descriptor"), [0u8; 4]).unwrap();
        assert_eq!(physical_key(&bt.join("input/input40")), bt);
        assert_eq!(pad_name(&bt, "Wireless Pad"), "Wireless Pad");
        fs::remove_dir_all(&root).unwrap();
    }
}
