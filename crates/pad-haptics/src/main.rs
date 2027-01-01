//! Find the actuators of game controllers and drive them.

mod discover;
mod dualsense;
mod evdev;
mod flydigi;
mod hidraw;
mod journal;
mod json;
mod kinds;
mod listen;
mod protocols;
mod quad;
mod rig;
mod sound;
mod standin;
mod stats;
mod uhid;
mod ui;
mod ward;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use discover::ff;

/// Set by SIGINT, SIGTERM and SIGHUP. Every loop that keeps a motor running checks it, so the
/// motors are switched off before the process leaves.
static STOP: AtomicBool = AtomicBool::new(false);
/// How many such signals arrived, which one came last, and whether the kernel made it
/// itself, as it does for Ctrl+C in a terminal.
static SIGNALS: AtomicU32 = AtomicU32::new(0);
static SIGNAL: AtomicI32 = AtomicI32::new(0);
static BY_KERNEL: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(signal: libc::c_int, info: *mut libc::siginfo_t, _context: *mut libc::c_void) {
    STOP.store(true, Ordering::SeqCst);
    SIGNAL.store(signal, Ordering::SeqCst);
    // SAFETY: a handler installed with SA_SIGINFO is given a valid `siginfo_t`, and reading
    // a field of it is allowed in a signal handler.
    let by_kernel = !info.is_null() && unsafe { (*info).si_code } > 0;
    BY_KERNEL.store(by_kernel, Ordering::SeqCst);
    SIGNALS.fetch_add(1, Ordering::SeqCst);
}

fn watch_signals() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the action is fully set before it is installed, and the handler only stores
        // to atomics, which is allowed in a signal handler.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction =
                on_signal as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) as usize;
            // Calls that were waiting go on waiting, as they did with `signal`.
            action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

pub fn stopping() -> bool {
    STOP.load(Ordering::SeqCst)
}

/// What this program was told by signals so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Told {
    /// How many signals arrived.
    pub count: u32,
    /// The last of them.
    pub signal: i32,
    /// Whether the kernel made it itself. A terminal's Ctrl+C is told to every program in
    /// the foreground by the kernel, so a command this program runs has heard it already.
    pub by_kernel: bool,
}

pub fn told() -> Told {
    Told {
        count: SIGNALS.load(Ordering::SeqCst),
        signal: SIGNAL.load(Ordering::SeqCst),
        by_kernel: BY_KERNEL.load(Ordering::SeqCst),
    }
}

/// Sleep, but wake early when asked to stop.
pub fn nap(length: Duration) {
    let end = Instant::now() + length;
    while !stopping() {
        match end.checked_duration_since(Instant::now()) {
            Some(left) if !left.is_zero() => std::thread::sleep(left.min(Duration::from_millis(20))),
            _ => break,
        }
    }
}

/// The words of a command line that have not been used yet.
pub struct Args {
    rest: Vec<String>,
}

impl Args {
    fn new(rest: Vec<String>) -> Args {
        Args { rest }
    }

    /// Take everything after the first `--`, which is another program's command line and
    /// none of this program's business. To be called before any option is looked for.
    pub fn after_dashes(&mut self) -> Option<Vec<String>> {
        let at = self.rest.iter().position(|a| a == "--")?;
        let after = self.rest.split_off(at + 1);
        self.rest.pop();
        Some(after)
    }

    /// Take the first word when it is not an option.
    pub fn command(&mut self) -> Option<String> {
        self.rest.first().is_some_and(|a| !a.starts_with('-')).then(|| self.rest.remove(0))
    }

    pub fn flag(&mut self, name: &str) -> bool {
        match self.rest.iter().position(|a| a == name) {
            Some(i) => {
                self.rest.remove(i);
                true
            }
            None => false,
        }
    }

    fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        let Some(i) = self.rest.iter().position(|a| a == name) else {
            return Ok(None);
        };
        if i + 1 >= self.rest.len() {
            return Err(format!("{name} needs a value"));
        }
        self.rest.remove(i);
        Ok(Some(self.rest.remove(i)))
    }

    pub fn number<T: FromStr>(&mut self, name: &str) -> Result<Option<T>, String> {
        match self.value(name)? {
            Some(text) => text.parse().map(Some).map_err(|_| format!("{name}: {text} is not a valid number")),
            None => Ok(None),
        }
    }

    pub fn text(&mut self, name: &str) -> Result<Option<String>, String> {
        self.value(name)
    }

    pub fn path(&mut self, name: &str) -> Result<Option<PathBuf>, String> {
        Ok(self.value(name)?.map(PathBuf::from))
    }

    /// Fail when something was given that no option took.
    pub fn finish(self) -> Result<(), String> {
        match self.rest.first() {
            Some(extra) => Err(format!("unexpected argument: {extra}")),
            None => Ok(()),
        }
    }
}

/// `pad-haptics probe`: what is connected and how each actuator can be reached. Reads sysfs
/// only; nothing is opened on a device.
fn probe(args: Args) -> Result<(), String> {
    args.finish()?;
    let pads = discover::pads();
    if pads.is_empty() {
        println!("no game controller found");
        println!("(a wireless receiver only shows its controller while the controller is awake)");
    }
    for pad in &pads {
        println!("{}", pad.name);
        for f in &pad.ff {
            let access = if f.usable { "open" } else { "closed to this user" };
            println!(
                "  kernel force feedback  {}  \"{}\": {}  [{access}]",
                f.node.display(),
                f.name,
                f.caps.names().join(", ")
            );
            if f.caps.has(ff::RUMBLE) {
                println!("      two grip motors, strong and weak: pad-haptics rumble");
            }
        }
        for c in &pad.channels {
            let verdict = c.info.access();
            let access = if c.usable {
                "open".to_string()
            } else if verdict.allowed() {
                "closed: udev rule not installed, run ./install.sh".to_string()
            } else {
                format!("closed on purpose: {}", verdict.reason())
            };
            println!("  raw channel            {}  {}  [{access}]", c.node.display(), c.describe());
            for protocol in protocols::ALL.iter().filter(|protocol| (protocol.speaks)(c)) {
                println!("      {}", protocol.reaches);
            }
        }
        if sound::has_card(&pad.key) {
            println!("  sound card             part of this controller");
            let speaking = protocols::ALL.iter().filter(|protocol| pad.channels.iter().any(protocol.speaks));
            for line in speaking.filter_map(|protocol| protocol.through_card) {
                println!("      {line}");
            }
        }
        if !drivable(pad) {
            println!("  {NOTHING_TO_DRIVE}");
        }
    }
    // Asked of the file system only: the node is not opened.
    let node = Path::new(uhid::NODE);
    println!("a stand-in controller");
    println!(
        "  made through           {}  [{}]",
        node.display(),
        stand_in_access(discover::usable(node), node.exists())
    );
    println!("      a controller in software that games drive in detail: pad-haptics stand-in");
    Ok(())
}

/// Said by `probe` about a controller with nothing that this program can move.
const NOTHING_TO_DRIVE: &str = "nothing here can be driven: connected this way, its driver offers no rumble \
     and it shows no channel this program knows. Another mode of the controller may.";

/// Whether `pad` has anything this program can move: rumble through the kernel, or a
/// channel that speaks a protocol it knows.
fn drivable(pad: &discover::Pad) -> bool {
    pad.ff.iter().any(|f| f.caps.has(ff::RUMBLE))
        || pad.channels.iter().any(|channel| protocols::known(&protocols::ALL, channel))
}

/// What `probe` says about the node a stand-in is made through.
fn stand_in_access(usable: bool, there: bool) -> &'static str {
    match (usable, there) {
        (true, _) => "open",
        (false, true) => "closed: ./install.sh --stand-in opens it",
        (false, false) => "not there: this kernel offers no uhid",
    }
}

/// Percent to the 0 to 65535 scale of kernel rumble.
fn magnitude(percent: u8) -> u16 {
    ((u32::from(percent.min(100)) * 65_535 + 50) / 100) as u16
}

/// Longest a single `rumble` call runs.
const MAX_RUMBLE_MS: u64 = 5_000;

/// `pad-haptics rumble`: the two grip motors of any controller, through the kernel.
fn rumble(mut args: Args) -> Result<(), String> {
    let device = args.path("--device")?;
    let strong: u8 = args.number("--strong")?.unwrap_or(60);
    let weak: u8 = args.number("--weak")?.unwrap_or(60);
    let ms: u64 = args.number::<u64>("--ms")?.unwrap_or(600).min(MAX_RUMBLE_MS);
    args.finish()?;
    let pads = discover::pads();
    let found: Vec<(&discover::Pad, &discover::ForceFeedback)> = pads
        .iter()
        .flat_map(|p| p.ff.iter().map(move |f| (p, f)))
        .filter(|(_, f)| f.caps.has(ff::RUMBLE) && device.as_ref().is_none_or(|d| *d == f.node))
        .collect();
    let (pad, target) = match found.as_slice() {
        [] => return Err("no controller with rumble found".to_string()),
        [one] => *one,
        many => {
            let list: Vec<String> =
                many.iter().map(|(p, f)| format!("  {}  {}", f.node.display(), p.name)).collect();
            return Err(format!(
                "several controllers can rumble, pick one with --device:\n{}",
                list.join("\n")
            ));
        }
    };
    if !target.usable {
        return Err(format!("{} cannot be opened by this user", target.node.display()));
    }
    let mut effect = evdev::Rumble::open(&target.node)
        .map_err(|e| format!("cannot open {}: {e}", target.node.display()))?;
    println!("{}: strong {strong} %, weak {weak} % for {ms} ms on {}", pad.name, target.node.display());
    effect.play(magnitude(strong), magnitude(weak), ms as u16).map_err(|e| format!("rumble failed: {e}"))?;
    nap(Duration::from_millis(ms));
    effect.stop().map_err(|e| format!("stopping failed: {e}"))
}

/// `pad-haptics rest`: every connected controller back to how it is without this program.
/// For after a program that ended before it could clean up.
fn rest(mut args: Args) -> Result<(), String> {
    let wanted = args.text("--pad")?;
    args.finish()?;
    let pads = rig::pads(wanted.as_deref());
    if pads.is_empty() {
        return Err("no game controller found (a wireless one only shows up while it is awake)".to_string());
    }
    let journal = journal::Journal::create("rest");
    let mut failed = Vec::new();
    for pad in &pads {
        match rig::open_pad(pad, &journal).and_then(|mut rig| rig.rest()) {
            Ok(done) => println!("{}: {done}", pad.name),
            Err(why) => {
                println!("{}: not put back: {why}", pad.name);
                failed.push(pad.name.as_str());
            }
        }
    }
    if let Some(path) = journal.path() {
        println!("journal: {}", path.display());
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "not put back: {}. Switching the controller off and on does it as well.",
            failed.join(", ")
        ))
    }
}

const USAGE: &str = "pad-haptics <command>
  probe                      list controllers, their actuators and how each can be reached
  rumble [--device /dev/input/eventN] [--strong P] [--weak P] [--ms N]
                             the two grip motors of any controller, P in percent, at most 5 s
  ui [--port N] [--pad NAME] [--no-open]
                             a page in the browser for trying every motor by hand
  listen [--pad NAME] [--max P] [--gain DB] [--delay MS] [--music] [--presses | --no-presses]
         [--kernel] [--both] [--leave PLACES] [--seconds N] [--stdin] [--dry-run [--coils]]
         [--trace] [--no-kinds] [-- COMMAND ...]
                             what this computer plays, as vibration on the connected controller.
                             Music is left out once it is recognized, unless --music asks for it.
                             What follows a press of a button is felt in full and the rest softer.
                             --presses: the rest not at all. --no-presses: all of it the same.
                             --trace: twenty times a second the journal gets how loud the sound
                             was, what became of it, whether something was pressed and what the
                             motors were told. Never the sound itself or which button.
                             A sound that goes on and is noise is felt softly, and the beeps
                             of a warning are felt one by one. With the model
                             of ./install.sh --model, kinds of sound are named and remembered,
                             which lets more such sounds pass and less music. --no-kinds: not.
                             With a command: for as long as that command runs, which is how a
                             game without vibration gets some (in Steam's launch options:
                             pad-haptics listen -- %command%)
  stand-in [--pad NAME] [--bluetooth] [--swap-upper] [--max P] [-- COMMAND ...]
                             a controller that is not there, of a kind games drive in detail. What
                             a game asks of it, the rumble and what each trigger is to do, is
                             played on the motors of the connected one. With a command it lasts as
                             long as the command, which is told to pass the real controller over.
                             --bluetooth: say it is connected that way, for programs that pass
                             over a controller on a cable they cannot find a cable for.
                             --swap-upper: swap the two upper face buttons, if they are the wrong
                             way round. Needs /dev/uhid, which ./install.sh --stand-in opens
  rest [--pad NAME]          every controller back to how it is without this program: motors off,
                             triggers free, coils given back. For after a program that ended badly
  channel <command>          the tools a vendor channel brings, where its protocol has some
  --help, --version          this text, and which version this is";

/// Said when no connected controller has a channel that brings tools.
const NO_CHANNEL_TOOLS: &str = "no connected controller has a vendor channel that brings tools of its own.\n\
     A wireless receiver only shows its controller while the controller is awake:\n\
     press a button on it and try again. `pad-haptics probe` lists what is connected.";

/// `pad-haptics channel`: the tools of the vendor channel that is connected. Which protocol
/// answers is decided by what the controller declares, and no command names a maker.
fn channel(args: Args) -> Result<(), String> {
    match protocols::tools_for(&protocols::ALL, &discover::pads()) {
        Some((run, _)) => run(args),
        None => Err(NO_CHANNEL_TOOLS.to_string()),
    }
}

/// Every command, and the tools of every protocol that brings some.
fn help() -> String {
    let tools = protocols::ALL.iter().filter_map(|protocol| protocol.tools);
    tools.fold(USAGE.to_string(), |text, (_, usage)| text + "\n\n" + usage)
}

/// What a command line asks for before any command is looked at.
#[derive(Debug, PartialEq, Eq)]
enum Asked {
    Help,
    Version,
}

/// Help or the version, when the words ask for one. What follows `--` is another program's
/// command line and is not looked at.
fn asked(words: &[String]) -> Option<Asked> {
    let mut found = None;
    let mut after_option = false;
    for (at, word) in words.iter().take_while(|word| *word != "--").enumerate() {
        match word.as_str() {
            "--help" | "-h" => return Some(Asked::Help),
            "help" if at == 0 => return Some(Asked::Help),
            // Not the value of an option, such as a controller that is called -V.
            "--version" | "-V" if !after_option => found = Some(Asked::Version),
            _ => {}
        }
        after_option = word.starts_with("--");
    }
    found
}

fn main() -> ExitCode {
    watch_signals();
    let words: Vec<String> = std::env::args().skip(1).collect();
    match asked(&words) {
        Some(Asked::Help) => {
            println!("{}", help());
            return ExitCode::SUCCESS;
        }
        Some(Asked::Version) => {
            println!("pad-haptics {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        None => {}
    }
    let mut args = Args::new(words);
    let done = |result: Result<(), String>| result.map(|()| ExitCode::SUCCESS);
    let result = match args.command().as_deref() {
        Some("probe") => done(probe(args)),
        Some("rumble") => done(rumble(args)),
        Some("ui") => done(ui::run(args)),
        Some("listen") => listen::run(args),
        Some("stand-in") => standin::run(args),
        Some("rest") => done(rest(args)),
        Some("channel") => done(channel(args)),
        None => match args.rest.first() {
            Some(option) => Err(format!("{option} is not a command\n{USAGE}")),
            None => {
                println!("{}", help());
                return ExitCode::SUCCESS;
            }
        },
        Some(other) => Err(format!("unknown command: {other}\n{USAGE}")),
    };
    match result {
        Ok(code) if code == ExitCode::SUCCESS && stopping() => ExitCode::from(130),
        Ok(code) => code,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Args {
        Args::new(words.iter().map(|w| w.to_string()).collect())
    }

    #[test]
    fn takes_commands_flags_and_values() {
        let mut a = args(&["channel", "vibrate", "--left-grip", "40", "--quick", "--node", "/dev/hidraw3"]);
        assert_eq!(a.command().as_deref(), Some("channel"));
        assert_eq!(a.command().as_deref(), Some("vibrate"));
        assert_eq!(a.command(), None);
        assert!(a.flag("--quick"));
        assert!(!a.flag("--quick"));
        assert_eq!(a.number::<u8>("--left-grip"), Ok(Some(40)));
        assert_eq!(a.number::<u8>("--right-grip"), Ok(None));
        assert_eq!(a.path("--node"), Ok(Some(PathBuf::from("/dev/hidraw3"))));
        assert_eq!(a.finish(), Ok(()));
    }

    #[test]
    fn what_follows_two_dashes_is_another_programs_command_line() {
        let mut a = args(&["listen", "--max", "50", "--", "game", "--pad", "x", "--", "--max"]);
        assert_eq!(a.command().as_deref(), Some("listen"));
        assert_eq!(
            a.after_dashes(),
            Some(vec!["game", "--pad", "x", "--", "--max"].into_iter().map(String::from).collect())
        );
        assert_eq!(a.text("--pad"), Ok(None), "its options are not taken for ours");
        assert_eq!(a.number::<u8>("--max"), Ok(Some(50)));
        assert_eq!(a.finish(), Ok(()));

        let mut none = args(&["--max", "50"]);
        assert_eq!(none.after_dashes(), None);
        let mut empty = args(&["--max", "50", "--"]);
        assert_eq!(empty.after_dashes(), Some(Vec::new()));
        assert_eq!(empty.number::<u8>("--max"), Ok(Some(50)));
    }

    #[test]
    fn reports_bad_command_lines() {
        assert!(args(&["--ms"]).number::<u64>("--ms").is_err());
        assert!(args(&["--ms", "soon"]).number::<u64>("--ms").is_err());
        assert!(args(&["--ms", "300"]).number::<u8>("--ms").is_err());
        assert_eq!(args(&["--what"]).finish(), Err("unexpected argument: --what".to_string()));
    }

    #[test]
    fn help_and_the_version_are_asked_for_anywhere_before_two_dashes() {
        let words = |text: &[&str]| -> Vec<String> { text.iter().map(|w| w.to_string()).collect() };
        assert_eq!(asked(&words(&["--help"])), Some(Asked::Help));
        assert_eq!(asked(&words(&["-h"])), Some(Asked::Help));
        assert_eq!(asked(&words(&["help"])), Some(Asked::Help));
        assert_eq!(asked(&words(&["listen", "--help"])), Some(Asked::Help));
        assert_eq!(asked(&words(&["channel", "vibrate", "-h"])), Some(Asked::Help));
        assert_eq!(asked(&words(&["--version"])), Some(Asked::Version));
        assert_eq!(asked(&words(&["-V"])), Some(Asked::Version));
        // Help wins, wherever it stands.
        assert_eq!(asked(&words(&["--version", "--help"])), Some(Asked::Help));
        // A controller may be called help or -V, and a game has options of its own.
        assert_eq!(asked(&words(&["listen", "--pad", "help"])), None);
        assert_eq!(asked(&words(&["listen", "--pad", "-V"])), None);
        assert_eq!(asked(&words(&["listen", "--", "game", "--help", "--version"])), None);
        assert_eq!(asked(&words(&["listen", "--max", "50"])), None);
        assert_eq!(asked(&words(&[])), None);
    }

    #[test]
    fn the_tools_of_a_channel_are_chosen_by_what_is_connected() {
        // Two made-up protocols, told apart by the usage page their channel declares.
        fn first(channel: &discover::Channel) -> bool {
            channel.info.own.iter().any(|top| top.page == 0xff11)
        }
        fn second(channel: &discover::Channel) -> bool {
            channel.info.own.iter().any(|top| top.page == 0xff22)
        }
        fn ran_first(_: Args) -> Result<(), String> {
            Err("first".to_string())
        }
        fn ran_second(_: Args) -> Result<(), String> {
            Err("second".to_string())
        }
        fn opens_nothing(_: &discover::Pad, _: &journal::Journal) -> protocols::Opened {
            None
        }
        let protocol = |speaks, tools| protocols::Protocol {
            speaks,
            reaches: "",
            through_card: None,
            open: opens_nothing,
            tools,
        };
        // The one in the middle brings no tools, so it is passed over.
        let modules = [
            protocol(first, Some((ran_first as fn(Args) -> Result<(), String>, ""))),
            protocol(second, None),
            protocol(second, Some((ran_second as fn(Args) -> Result<(), String>, ""))),
        ];
        let channel = |page: u16| discover::Channel {
            node: PathBuf::from("/dev/hidraw99"),
            id: Some(discover::HidId { bus: 3, vendor: 0x1234, product: 0x5678 }),
            info: hid_topology::HidrawInfo {
                hid_dir: PathBuf::new(),
                own: vec![hid_topology::TopLevel { page, usage: 1 }],
                usb_device: None,
                siblings: Vec::new(),
                unsettled: 0,
            },
            usable: true,
        };
        let pad = |pages: &[u16]| discover::Pad {
            key: PathBuf::from("/sys/devices/made-up"),
            name: "made-up".to_string(),
            ff: Vec::new(),
            channels: pages.iter().map(|page| channel(*page)).collect(),
        };
        let chosen =
            |pads: &[discover::Pad]| protocols::tools_for(&modules, pads).map(|(run, _)| run(args(&[])));
        assert!(protocols::known(&modules, &channel(0xff22)));
        assert!(!protocols::known(&modules, &channel(0x0001)));
        assert_eq!(chosen(&[pad(&[0xff22])]), Some(Err("second".to_string())));
        assert_eq!(chosen(&[pad(&[0x0001]), pad(&[0x0001, 0xff11])]), Some(Err("first".to_string())));
        assert_eq!(chosen(&[pad(&[0x0001])]), None, "a controller that no module knows");
        assert_eq!(chosen(&[]), None);
    }

    #[test]
    fn the_help_holds_every_command_and_the_tools_a_protocol_brings() {
        let help = help();
        for command in ["probe", "rumble", "ui", "listen", "stand-in", "rest", "channel"] {
            assert!(help.contains(&format!("\n  {command} ")), "{command} is missing");
        }
        assert!(help.contains("pad-haptics channel <command>"));
    }

    #[test]
    fn a_controller_with_nothing_to_move_is_told_apart() {
        let pad = |ff: Vec<discover::ForceFeedback>| discover::Pad {
            key: PathBuf::from("/sys/devices/made-up"),
            name: "made-up".to_string(),
            ff,
            channels: Vec::new(),
        };
        // The way the kernel prints `capabilities/ff`: rumble is bit 0x50, gain bit 0x60.
        let force = |bits: &str| discover::ForceFeedback {
            node: PathBuf::from("/dev/input/event99"),
            name: "made-up".to_string(),
            caps: discover::FfCaps::parse(bits),
            usable: true,
        };
        assert!(!drivable(&pad(Vec::new())), "no force feedback at all");
        assert!(!drivable(&pad(vec![force("100000000 0")])), "force feedback without rumble");
        assert!(drivable(&pad(vec![force("10000 0")])));
    }

    #[test]
    fn says_why_a_stand_in_cannot_be_made() {
        assert_eq!(stand_in_access(true, true), "open");
        assert!(stand_in_access(false, true).contains("--stand-in"));
        assert!(stand_in_access(false, false).contains("no uhid"));
    }

    #[test]
    fn scales_percent_to_kernel_magnitude() {
        assert_eq!(magnitude(0), 0);
        assert_eq!(magnitude(50), 32_768);
        assert_eq!(magnitude(100), 65_535);
        assert_eq!(magnitude(200), 65_535);
    }
}
