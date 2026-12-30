//! udev helper. Exit status 0 means "the person at the seat may open this raw HID node".
//!
//! udev runs this as root for every hidraw node, so it only reads a handful of small sysfs
//! files, never opens the device, and takes nothing but the sysfs path as input.

use std::path::Path;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::Duration;

/// A device's interfaces are registered one after the other, within milliseconds. When the
/// answer could still change, look again a few times before settling on "no".
const SECOND_LOOKS: u32 = 10;
const SECOND_LOOK_PAUSE: Duration = Duration::from_millis(50);

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let (explain, path) = match (args.next(), args.next()) {
        (Some(flag), Some(path)) if flag == "--explain" => (true, path),
        (Some(path), None) => (false, path),
        _ => {
            eprintln!("usage: pad-hidraw-acl [--explain] <sysfs path of a hidraw node>");
            return ExitCode::from(2);
        }
    };
    let mut looked = hid_topology::inspect_hidraw(Path::new(&path));
    for _ in 0..SECOND_LOOKS {
        match &looked {
            Ok(info) if info.may_still_change() => {
                sleep(SECOND_LOOK_PAUSE);
                looked = hid_topology::inspect_hidraw(Path::new(&path));
            }
            _ => break,
        }
    }
    match looked {
        Ok(info) => {
            let access = info.access();
            if explain {
                let verdict = if access.allowed() { "allow" } else { "deny" };
                println!("{verdict}: {}", access.reason());
            }
            if access.allowed() { ExitCode::SUCCESS } else { ExitCode::from(1) }
        }
        Err(err) => {
            if explain {
                println!("deny: {err}");
            }
            ExitCode::from(1)
        }
    }
}
