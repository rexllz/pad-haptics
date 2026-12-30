//! What kind of HID interface is this, judged only from what the device declares about itself.
//!
//! Nothing here knows a vendor, a product or a driver name. The questions are answered from the
//! HID report descriptor and the USB interface descriptors that the kernel exposes in sysfs, so a
//! controller that did not exist when this was written is classified the same way.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The usage that opens a top-level collection of a report descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopLevel {
    pub page: u16,
    pub usage: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Joystick, gamepad, wheel and similar game input.
    Controller,
    /// A vendor-defined page: the meaning is private to the manufacturer.
    Vendor,
    /// Keyboard, mouse, consumer keys and everything else that is not game input.
    Other,
}

/// HID usage pages, from the USB-IF "HID Usage Tables". They are part of the standard, not of
/// any product, and this is the only place that names them.
mod page {
    pub const GENERIC_DESKTOP: u16 = 0x01;
    pub const SIMULATION: u16 = 0x02;
    pub const GAME: u16 = 0x05;
    pub const VENDOR_FIRST: u16 = 0xFF00;
}

/// Generic Desktop usages that mean "game controller".
const GD_JOYSTICK: u16 = 0x04;
const GD_GAMEPAD: u16 = 0x05;
const GD_MULTI_AXIS: u16 = 0x08;

impl TopLevel {
    pub fn kind(self) -> Kind {
        match (self.page, self.usage) {
            (page::GENERIC_DESKTOP, GD_JOYSTICK | GD_GAMEPAD | GD_MULTI_AXIS) => Kind::Controller,
            (page::SIMULATION | page::GAME, _) => Kind::Controller,
            (p, _) if p >= page::VENDOR_FIRST => Kind::Vendor,
            _ => Kind::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescError {
    /// An item says it is longer than what is left of the descriptor.
    Truncated,
    /// More End Collection items than Collection items.
    Unbalanced,
    /// Larger than any real descriptor; refuse instead of spending time on it.
    TooLarge,
}

/// Report descriptors are a few hundred bytes. The HID core itself refuses more than 4096.
pub const MAX_DESCRIPTOR: usize = 4096;

/// Item types and tags, HID 1.11 section 6.2.2.
mod item {
    pub const LONG: u8 = 0xFE;
    pub const TYPE_MAIN: u8 = 0;
    pub const TYPE_GLOBAL: u8 = 1;
    pub const TYPE_LOCAL: u8 = 2;
    pub const MAIN_INPUT: u8 = 0x8;
    pub const MAIN_OUTPUT: u8 = 0x9;
    pub const MAIN_COLLECTION: u8 = 0xA;
    pub const MAIN_FEATURE: u8 = 0xB;
    pub const MAIN_END_COLLECTION: u8 = 0xC;
    pub const GLOBAL_USAGE_PAGE: u8 = 0x0;
    pub const GLOBAL_REPORT_SIZE: u8 = 0x7;
    pub const GLOBAL_REPORT_ID: u8 = 0x8;
    pub const GLOBAL_REPORT_COUNT: u8 = 0x9;
    pub const GLOBAL_PUSH: u8 = 0xA;
    pub const GLOBAL_POP: u8 = 0xB;
    pub const LOCAL_USAGE: u8 = 0x0;
}

/// One short item of a report descriptor.
struct Item {
    kind: u8,
    tag: u8,
    value: u32,
    /// Number of data bytes: 0, 1, 2 or 4.
    size: usize,
}

/// Walk the short items of a report descriptor in order. Long items carry nothing that is
/// defined and are passed over.
fn each_item(desc: &[u8], mut visit: impl FnMut(Item) -> Result<(), DescError>) -> Result<(), DescError> {
    if desc.len() > MAX_DESCRIPTOR {
        return Err(DescError::TooLarge);
    }
    // One prefix byte, then 0, 1, 2 or 4 data bytes.
    let mut i = 0;
    while i < desc.len() {
        let prefix = desc[i];
        if prefix == item::LONG {
            let size = *desc.get(i + 1).ok_or(DescError::Truncated)? as usize;
            i = i.checked_add(3 + size).ok_or(DescError::Truncated)?;
            if i > desc.len() {
                return Err(DescError::Truncated);
            }
            continue;
        }
        let size = match prefix & 0b11 {
            3 => 4,
            n => n as usize,
        };
        let data = desc.get(i + 1..i + 1 + size).ok_or(DescError::Truncated)?;
        let value = data.iter().rev().fold(0u32, |acc, b| (acc << 8) | *b as u32);
        visit(Item { kind: (prefix >> 2) & 0b11, tag: prefix >> 4, value, size })?;
        i += 1 + size;
    }
    Ok(())
}

/// List the usages of the top-level collections of a report descriptor, in order.
pub fn top_level_collections(desc: &[u8]) -> Result<Vec<TopLevel>, DescError> {
    let mut out = Vec::new();
    let mut depth = 0u32;
    let mut page = 0u32;
    let mut pages = Vec::new();
    // The first usage since the last main item names the collection that follows.
    let mut usage: Option<(u32, bool)> = None;
    each_item(desc, |it| {
        match (it.kind, it.tag) {
            (item::TYPE_GLOBAL, item::GLOBAL_USAGE_PAGE) => page = it.value,
            (item::TYPE_GLOBAL, item::GLOBAL_PUSH) => pages.push(page),
            (item::TYPE_GLOBAL, item::GLOBAL_POP) => page = pages.pop().ok_or(DescError::Unbalanced)?,
            (item::TYPE_LOCAL, item::LOCAL_USAGE) => {
                if usage.is_none() {
                    // A four-byte usage carries its own page in the upper half.
                    usage = Some((it.value, it.size == 4));
                }
            }
            (item::TYPE_MAIN, tag) => {
                if tag == item::MAIN_COLLECTION {
                    if depth == 0 {
                        let (p, u) = match usage {
                            Some((v, true)) => (v >> 16, v & 0xFFFF),
                            Some((v, false)) => (page, v),
                            None => (page, 0),
                        };
                        out.push(TopLevel { page: p as u16, usage: u as u16 });
                    }
                    depth += 1;
                } else if tag == item::MAIN_END_COLLECTION {
                    depth = depth.checked_sub(1).ok_or(DescError::Unbalanced)?;
                }
                usage = None;
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(out)
}

/// The reports a descriptor declares, each with its id and its length in bytes without the
/// id. Id 0 stands for reports that carry no id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reports {
    pub input: Vec<(u8, usize)>,
    pub output: Vec<(u8, usize)>,
    pub feature: Vec<(u8, usize)>,
}

/// List the reports of a descriptor and how long each is, in the order they first appear.
/// What a channel declares here is what it takes: a writer can check its frames against it
/// before the first one is sent.
pub fn report_lengths(desc: &[u8]) -> Result<Reports, DescError> {
    #[derive(Clone, Copy, Default)]
    struct Global {
        id: u8,
        size: u32,
        count: u32,
    }
    // Bits of every report: input, output and feature.
    let mut bits: [Vec<(u8, u64)>; 3] = Default::default();
    let mut global = Global::default();
    let mut saved = Vec::new();
    each_item(desc, |it| {
        match (it.kind, it.tag) {
            (item::TYPE_GLOBAL, item::GLOBAL_REPORT_SIZE) => global.size = it.value,
            (item::TYPE_GLOBAL, item::GLOBAL_REPORT_COUNT) => global.count = it.value,
            (item::TYPE_GLOBAL, item::GLOBAL_REPORT_ID) => global.id = it.value as u8,
            (item::TYPE_GLOBAL, item::GLOBAL_PUSH) => saved.push(global),
            (item::TYPE_GLOBAL, item::GLOBAL_POP) => global = saved.pop().ok_or(DescError::Unbalanced)?,
            (item::TYPE_MAIN, tag) => {
                let kind = match tag {
                    item::MAIN_INPUT => 0,
                    item::MAIN_OUTPUT => 1,
                    item::MAIN_FEATURE => 2,
                    _ => return Ok(()),
                };
                let more = u64::from(global.size) * u64::from(global.count);
                match bits[kind].iter_mut().find(|(id, _)| *id == global.id) {
                    Some((_, sum)) => *sum = sum.saturating_add(more),
                    None => bits[kind].push((global.id, more)),
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    let [input, output, feature] =
        bits.map(|reports| reports.into_iter().map(|(id, bits)| (id, bits.div_ceil(8) as usize)).collect());
    Ok(Reports { input, output, feature })
}

/// One interface of a USB device, as far as it matters for telling a controller apart.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UsbInterface {
    pub number: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    /// Top-level collections of every HID device bound to this interface.
    pub hid: Vec<TopLevel>,
}

/// Xbox controllers do not use the HID class. Both generations announce themselves with a
/// vendor-specific class triple instead, and every driver, on every system, recognises a
/// compatible pad by exactly these numbers. They belong to the protocol, not to a product.
mod xbox {
    pub const CLASS_VENDOR: u8 = 0xFF;
    /// Xbox 360 protocol (XUSB): subclass 0x5D. The protocol byte tells wired, wireless and
    /// headset channels apart, so it is not checked.
    pub const SUBCLASS_360: u8 = 0x5D;
    /// Xbox One and Series protocol (GIP): subclass 0x47, protocol 0xD0.
    pub const SUBCLASS_GIP: u8 = 0x47;
    pub const PROTOCOL_GIP: u8 = 0xD0;
}

impl UsbInterface {
    pub fn is_controller(&self) -> bool {
        let xbox = self.class == xbox::CLASS_VENDOR
            && (self.subclass == xbox::SUBCLASS_360
                || (self.subclass == xbox::SUBCLASS_GIP && self.protocol == xbox::PROTOCOL_GIP));
        xbox || self.hid.iter().any(|t| t.kind() == Kind::Controller)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Allow(&'static str),
    Deny(&'static str),
}

impl Access {
    pub fn allowed(self) -> bool {
        matches!(self, Access::Allow(_))
    }

    pub fn reason(self) -> &'static str {
        match self {
            Access::Allow(r) | Access::Deny(r) => r,
        }
    }
}

/// Should the person sitting at the machine be allowed to open this raw HID node?
///
/// `own` are the top-level collections of the node itself, `siblings` the interfaces of the USB
/// device it belongs to (empty when it is not a USB device).
///
/// A raw HID node carries everything its interface sends, so a node that declares a keyboard, a
/// mouse or anything else that is not game input is never opened up: that would let any program
/// of the user read what is typed. What remains is game input itself, and vendor-defined
/// channels that sit on a device which is a game controller.
pub fn seat_access(own: &[TopLevel], siblings: &[UsbInterface]) -> Access {
    if own.is_empty() {
        return Access::Deny("the interface declares no collections");
    }
    if own.iter().any(|t| t.kind() == Kind::Other) {
        return Access::Deny("the interface carries input that is not game input");
    }
    if own.iter().any(|t| t.kind() == Kind::Controller) {
        return Access::Allow("game controller interface");
    }
    if siblings.iter().any(UsbInterface::is_controller) {
        return Access::Allow("vendor-defined interface of a game controller");
    }
    Access::Deny("vendor-defined interface, but the device is not a game controller")
}

fn read_hex_u8(path: &Path) -> Option<u8> {
    u8::from_str_radix(fs::read_to_string(path).ok()?.trim(), 16).ok()
}

/// Read a report descriptor from the sysfs directory of a HID device.
pub fn read_descriptor(hid_dir: &Path) -> io::Result<Vec<u8>> {
    let raw = fs::read(hid_dir.join("report_descriptor"))?;
    if raw.len() > MAX_DESCRIPTOR {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "report descriptor too large"));
    }
    Ok(raw)
}

/// The sysfs directory of the HID device behind a hidraw node (`/sys/class/hidraw/hidrawN` or
/// the device path udev hands out).
pub fn hid_dir_of_hidraw(hidraw_sys: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(hidraw_sys.join("device"))
}

/// The USB interface and USB device directories above a HID device, if it is a USB one.
pub fn usb_parents(hid_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    // A USB HID device sits directly below its interface. Look a little further up as well, so
    // that a driver adding a layer in between does not hide the interface.
    let iface = hid_dir.ancestors().skip(1).take(4).find(|d| d.join("bInterfaceClass").is_file())?;
    let device = iface.parent()?;
    device.join("idVendor").is_file().then(|| (iface.to_path_buf(), device.to_path_buf()))
}

/// Describe every interface of a USB device from its sysfs directory.
pub fn usb_interfaces(usb_device: &Path) -> Vec<UsbInterface> {
    let Ok(entries) = fs::read_dir(usb_device) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let Some(class) = read_hex_u8(&dir.join("bInterfaceClass")) else {
            continue;
        };
        let mut hid = Vec::new();
        if let Ok(children) = fs::read_dir(&dir) {
            for child in children.flatten() {
                if let Ok(desc) = read_descriptor(&child.path()) {
                    hid.extend(top_level_collections(&desc).unwrap_or_default());
                }
            }
        }
        out.push(UsbInterface {
            number: read_hex_u8(&dir.join("bInterfaceNumber")).unwrap_or(0),
            class,
            subclass: read_hex_u8(&dir.join("bInterfaceSubClass")).unwrap_or(0),
            protocol: read_hex_u8(&dir.join("bInterfaceProtocol")).unwrap_or(0),
            hid,
        });
    }
    out.sort_by_key(|i| i.number);
    out
}

/// Everything the access decision needs about one hidraw node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidrawInfo {
    pub hid_dir: PathBuf,
    pub own: Vec<TopLevel>,
    pub usb_device: Option<PathBuf>,
    pub siblings: Vec<UsbInterface>,
    /// Interfaces the device announces that could not be described yet, because the kernel is
    /// still setting them up.
    pub unsettled: usize,
}

impl HidrawInfo {
    pub fn access(&self) -> Access {
        seat_access(&self.own, &self.siblings)
    }

    /// True when the answer is "no" only because part of the device is not there yet. A
    /// device's interfaces appear one after the other, so a vendor channel that comes before
    /// the controller interface is first seen without it.
    pub fn may_still_change(&self) -> bool {
        !self.access().allowed() && self.unsettled > 0 && self.own.iter().all(|t| t.kind() == Kind::Vendor)
    }
}

/// USB interface class of HID devices, from the USB HID specification.
const USB_CLASS_HID: u8 = 0x03;

/// How many interfaces of a USB device cannot be described yet: announced by the device but
/// not registered, or HID interfaces whose report descriptor is not readable yet.
fn unsettled_interfaces(usb_device: &Path, seen: &[UsbInterface]) -> usize {
    let announced = fs::read_to_string(usb_device.join("bNumInterfaces"))
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(seen.len());
    let missing = announced.saturating_sub(seen.len());
    let unread = seen.iter().filter(|i| i.class == USB_CLASS_HID && i.hid.is_empty()).count();
    missing + unread
}

/// Inspect a hidraw node through sysfs. Nothing is opened on the device itself.
pub fn inspect_hidraw(hidraw_sys: &Path) -> io::Result<HidrawInfo> {
    let hid_dir = hid_dir_of_hidraw(hidraw_sys)?;
    let desc = read_descriptor(&hid_dir)?;
    let own = top_level_collections(&desc)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "malformed report descriptor"))?;
    let usb = usb_parents(&hid_dir);
    let siblings = usb.as_ref().map(|(_, dev)| usb_interfaces(dev)).unwrap_or_default();
    let unsettled = usb.as_ref().map(|(_, dev)| unsettled_interfaces(dev, &siblings)).unwrap_or(0);
    Ok(HidrawInfo { hid_dir, own, usb_device: usb.map(|(_, dev)| dev), siblings, unsettled })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_without_an_id_are_measured() {
        // A vendor channel with 32 bytes in and 32 bytes out, as one controller declares it.
        let desc = [
            0x06, 0xa0, 0xff, 0x09, 0x01, 0xa1, 0x01, 0x09, 0x03, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08,
            0x95, 0x20, 0x81, 0x02, 0x09, 0x05, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x20, 0x91,
            0x02, 0xc0,
        ];
        let reports = report_lengths(&desc).unwrap();
        assert_eq!(reports, Reports { input: vec![(0, 32)], output: vec![(0, 32)], feature: vec![] });
        assert_eq!(top_level_collections(&desc).unwrap(), [TopLevel { page: 0xffa0, usage: 0x01 }]);
    }

    #[test]
    fn reports_with_ids_are_measured_one_by_one() {
        let desc = [
            0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, // Generic Desktop, Game Pad, Collection
            0x85, 0x01, 0x75, 0x08, 0x95, 0x03, 0x81, 0x02, // id 1: 3 bytes in
            0x75, 0x01, 0x95, 0x0c, 0x81, 0x02, // and 12 bits more
            0x85, 0x02, 0x75, 0x08, 0x95, 0x2f, 0x91, 0x02, // id 2: 47 bytes out
            0x85, 0x05, 0x95, 0x28, 0xb1, 0x02, // id 5: 40 bytes feature
            0x85, 0x01, 0x75, 0x04, 0x95, 0x01, 0x81, 0x03, // id 1 again: 4 bits of padding
            0xc0,
        ];
        let reports = report_lengths(&desc).unwrap();
        assert_eq!(reports.input, [(1, 5)], "3 bytes, 12 bits and 4 bits");
        assert_eq!(reports.output, [(2, 47)]);
        assert_eq!(reports.feature, [(5, 40)]);
    }

    #[test]
    fn a_report_that_ends_inside_a_byte_takes_the_whole_byte() {
        // Twelve bits in, one bit out.
        let desc = [0x75, 0x01, 0x95, 0x0c, 0x81, 0x02, 0x95, 0x01, 0x91, 0x02];
        let reports = report_lengths(&desc).unwrap();
        assert_eq!((reports.input, reports.output), (vec![(0, 2)], vec![(0, 1)]));
    }

    #[test]
    fn pushed_and_popped_sizes_are_followed() {
        let desc = [
            0x75, 0x08, 0x95, 0x02, // 2 bytes
            0xa4, // push
            0x75, 0x10, 0x95, 0x04, 0x81, 0x02, // 8 bytes in
            0xb4, // pop
            0x91, 0x02, // 2 bytes out
        ];
        let reports = report_lengths(&desc).unwrap();
        assert_eq!((reports.input, reports.output), (vec![(0, 8)], vec![(0, 2)]));
        assert_eq!(report_lengths(&[0xb4]), Err(DescError::Unbalanced));
        assert_eq!(report_lengths(&[0x75]), Err(DescError::Truncated));
        assert_eq!(report_lengths(&vec![0; MAX_DESCRIPTOR + 1]), Err(DescError::TooLarge));
    }

    #[test]
    fn sizes_that_make_no_sense_do_not_overflow() {
        // Four-byte size and count at their largest, twice into the same report.
        let desc = [0x77, 0xff, 0xff, 0xff, 0xff, 0x97, 0xff, 0xff, 0xff, 0xff, 0x81, 0x02, 0x81, 0x02];
        assert!(report_lengths(&desc).is_ok());
    }

    // Descriptors read from a real 2.4 GHz gamepad receiver, one per HID interface.
    const RECEIVER_VENDOR: &[u8] = &[
        0x06, 0x80, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x02, 0x09, 0x02, 0xA1, 0x00, 0x09, 0x03, 0x15, 0x00,
        0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x3F, 0x81, 0x02, 0x09, 0x05, 0x91, 0x02, 0xC0, 0xC0,
    ];

    // Hand-built descriptors for kinds of device the code was not written around.
    const KEYBOARD: &[u8] = &[0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0xC0];
    const MOUSE: &[u8] = &[0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0x09, 0x01, 0xA1, 0x00, 0xC0, 0xC0];
    const GAMEPAD: &[u8] = &[0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0xC0];
    const WHEEL_SIM: &[u8] = &[0x05, 0x02, 0x09, 0x04, 0xA1, 0x01, 0xC0];
    const GAMEPAD_PLUS_VENDOR: &[u8] =
        &[0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, 0xC0, 0x06, 0x00, 0xFF, 0x09, 0x20, 0xA1, 0x01, 0xC0];
    const KEYBOARD_PLUS_VENDOR: &[u8] =
        &[0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0xC0, 0x06, 0x00, 0xFF, 0x09, 0x20, 0xA1, 0x01, 0xC0];
    // Consumer control keys with a four-byte usage that carries its own page.
    const CONSUMER_EXTENDED: &[u8] = &[0x0B, 0x01, 0x00, 0x0C, 0x00, 0xA1, 0x01, 0xC0];

    fn tops(d: &[u8]) -> Vec<TopLevel> {
        top_level_collections(d).unwrap()
    }

    fn xinput_iface() -> UsbInterface {
        UsbInterface { number: 0, class: 0xFF, subclass: 0x5D, protocol: 0x01, hid: vec![] }
    }

    #[test]
    fn reads_top_level_usages() {
        assert_eq!(tops(RECEIVER_VENDOR), [TopLevel { page: 0xFF80, usage: 1 }]);
        assert_eq!(tops(KEYBOARD), [TopLevel { page: 1, usage: 6 }]);
        assert_eq!(tops(MOUSE), [TopLevel { page: 1, usage: 2 }]);
        assert_eq!(
            tops(GAMEPAD_PLUS_VENDOR),
            [TopLevel { page: 1, usage: 5 }, TopLevel { page: 0xFF00, usage: 0x20 }]
        );
        assert_eq!(tops(CONSUMER_EXTENDED), [TopLevel { page: 0x0C, usage: 1 }]);
    }

    #[test]
    fn classifies_usages() {
        assert_eq!(tops(RECEIVER_VENDOR)[0].kind(), Kind::Vendor);
        assert_eq!(tops(GAMEPAD)[0].kind(), Kind::Controller);
        assert_eq!(tops(WHEEL_SIM)[0].kind(), Kind::Controller);
        assert_eq!(tops(KEYBOARD)[0].kind(), Kind::Other);
        assert_eq!(tops(MOUSE)[0].kind(), Kind::Other);
        assert_eq!(tops(CONSUMER_EXTENDED)[0].kind(), Kind::Other);
    }

    #[test]
    fn rejects_malformed_descriptors() {
        assert_eq!(top_level_collections(&[0x06, 0x80]), Err(DescError::Truncated));
        assert_eq!(top_level_collections(&[0xC0]), Err(DescError::Unbalanced));
        assert_eq!(top_level_collections(&[0xFE, 0x10, 0x00]), Err(DescError::Truncated));
        assert_eq!(top_level_collections(&vec![0; MAX_DESCRIPTOR + 1]), Err(DescError::TooLarge));
        assert_eq!(top_level_collections(&[]), Ok(vec![]));
    }

    #[test]
    fn skips_long_items() {
        let mut d = vec![0xFE, 0x02, 0x00, 0xAA, 0xBB];
        d.extend_from_slice(GAMEPAD);
        assert_eq!(tops(&d), [TopLevel { page: 1, usage: 5 }]);
    }

    #[test]
    fn vendor_channel_of_a_controller_is_opened() {
        let siblings = [
            xinput_iface(),
            UsbInterface { number: 2, class: 3, subclass: 1, protocol: 1, hid: tops(KEYBOARD) },
            UsbInterface { number: 3, class: 3, subclass: 1, protocol: 2, hid: tops(MOUSE) },
            UsbInterface { number: 4, class: 3, subclass: 0, protocol: 0, hid: tops(RECEIVER_VENDOR) },
        ];
        assert!(seat_access(&tops(RECEIVER_VENDOR), &siblings).allowed());
        // The keyboard and mouse interfaces of that same device stay closed.
        assert!(!seat_access(&tops(KEYBOARD), &siblings).allowed());
        assert!(!seat_access(&tops(MOUSE), &siblings).allowed());
    }

    #[test]
    fn vendor_channel_of_something_else_stays_closed() {
        // A keyboard with a configuration channel: no controller anywhere on the device.
        let siblings = [
            UsbInterface { number: 0, class: 3, subclass: 1, protocol: 1, hid: tops(KEYBOARD) },
            UsbInterface { number: 1, class: 3, subclass: 0, protocol: 0, hid: tops(RECEIVER_VENDOR) },
        ];
        assert!(!seat_access(&tops(RECEIVER_VENDOR), &siblings).allowed());
        assert!(!seat_access(&tops(RECEIVER_VENDOR), &[]).allowed());
    }

    #[test]
    fn game_input_is_opened_and_mixed_input_is_not() {
        assert!(seat_access(&tops(GAMEPAD), &[]).allowed());
        assert!(seat_access(&tops(GAMEPAD_PLUS_VENDOR), &[]).allowed());
        assert!(seat_access(&tops(WHEEL_SIM), &[]).allowed());
        // A keyboard next to a vendor page on one node would expose typing.
        assert!(!seat_access(&tops(KEYBOARD_PLUS_VENDOR), &[xinput_iface()]).allowed());
        assert!(!seat_access(&[], &[xinput_iface()]).allowed());
    }

    /// One interface of a fake device: number, class triple and, for HID, a report descriptor.
    type FakeIface<'a> = (u8, [u8; 3], Option<&'a [u8]>);

    /// Build a fake sysfs tree for one USB device and return the hidraw path of `ask`.
    fn fake_device(tag: &str, announced: usize, ifaces: &[FakeIface], ask: u8) -> PathBuf {
        let root = std::env::temp_dir().join(format!("hid-topology-test-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dev = root.join("usb1/1-2");
        fs::create_dir_all(&dev).unwrap();
        fs::write(dev.join("idVendor"), "1234\n").unwrap();
        fs::write(dev.join("bNumInterfaces"), format!("{announced:2}\n")).unwrap();
        let mut asked = None;
        for (n, [class, sub, proto], desc) in ifaces {
            let iface = dev.join(format!("1-2:1.{n}"));
            fs::create_dir_all(&iface).unwrap();
            fs::write(iface.join("bInterfaceNumber"), format!("{n:02x}\n")).unwrap();
            fs::write(iface.join("bInterfaceClass"), format!("{class:02x}\n")).unwrap();
            fs::write(iface.join("bInterfaceSubClass"), format!("{sub:02x}\n")).unwrap();
            fs::write(iface.join("bInterfaceProtocol"), format!("{proto:02x}\n")).unwrap();
            if let Some(desc) = desc {
                let hid = iface.join(format!("0003:1234:5678.000{n}"));
                let raw = hid.join("hidraw").join(format!("hidraw{n}"));
                fs::create_dir_all(&raw).unwrap();
                fs::write(hid.join("report_descriptor"), desc).unwrap();
                std::os::unix::fs::symlink(&hid, raw.join("device")).unwrap();
                if *n == ask {
                    asked = Some(raw);
                }
            }
        }
        asked.expect("the asked interface has a HID device")
    }

    #[test]
    fn inspects_a_device_through_sysfs() {
        let ifaces: &[FakeIface] = &[
            (0, [0xFF, 0x5D, 0x01], None),
            (1, [0x03, 0x01, 0x01], Some(KEYBOARD)),
            (2, [0x03, 0x00, 0x00], Some(RECEIVER_VENDOR)),
        ];
        let vendor = inspect_hidraw(&fake_device("pad", 3, ifaces, 2)).unwrap();
        assert_eq!(vendor.own, [TopLevel { page: 0xFF80, usage: 1 }]);
        assert_eq!(vendor.siblings.len(), 3);
        assert_eq!(vendor.unsettled, 0);
        assert!(vendor.access().allowed());
        assert!(!vendor.may_still_change());

        let keyboard = inspect_hidraw(&fake_device("pad-kbd", 3, ifaces, 1)).unwrap();
        assert!(!keyboard.access().allowed());
        // A keyboard stays closed whatever appears later.
        assert!(!keyboard.may_still_change());
    }

    #[test]
    fn a_vendor_channel_seen_before_its_controller_is_worth_a_second_look() {
        // The device announces two interfaces, only the vendor channel is registered so far.
        let early: &[FakeIface] = &[(0, [0x03, 0x00, 0x00], Some(RECEIVER_VENDOR))];
        let info = inspect_hidraw(&fake_device("early", 2, early, 0)).unwrap();
        assert!(!info.access().allowed());
        assert_eq!(info.unsettled, 1);
        assert!(info.may_still_change());

        // Same device once the gamepad interface is there.
        let late: &[FakeIface] =
            &[(0, [0x03, 0x00, 0x00], Some(RECEIVER_VENDOR)), (1, [0x03, 0x00, 0x00], Some(GAMEPAD))];
        let info = inspect_hidraw(&fake_device("late", 2, late, 0)).unwrap();
        assert!(info.access().allowed());
        assert_eq!(info.unsettled, 0);

        // A receiver with nothing connected: complete, and not a controller.
        let idle: &[FakeIface] = &[(0, [0x03, 0x00, 0x00], Some(RECEIVER_VENDOR))];
        let info = inspect_hidraw(&fake_device("idle", 1, idle, 0)).unwrap();
        assert!(!info.access().allowed());
        assert!(!info.may_still_change());
    }

    #[test]
    fn recognises_controller_interfaces() {
        assert!(xinput_iface().is_controller());
        let gip = UsbInterface { number: 0, class: 0xFF, subclass: 0x47, protocol: 0xD0, hid: vec![] };
        assert!(gip.is_controller());
        let hid_pad = UsbInterface { number: 0, class: 3, subclass: 0, protocol: 0, hid: tops(GAMEPAD) };
        assert!(hid_pad.is_controller());
        let other_vendor =
            UsbInterface { number: 1, class: 0xFF, subclass: 0xFD, protocol: 0x13, hid: vec![] };
        assert!(!other_vendor.is_controller());
        let storage = UsbInterface { number: 0, class: 8, subclass: 6, protocol: 0x50, hid: vec![] };
        assert!(!storage.is_controller());
    }
}
