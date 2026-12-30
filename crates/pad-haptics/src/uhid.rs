//! The kernel's way to let a program be a HID device: events written to and read from
//! `/dev/uhid`, laid out as `struct uhid_event` in `linux/uhid.h` says.
//!
//! Only the events a stand-in for a controller needs are here.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

/// Where the kernel offers it. The name is the kernel's own and is only written here.
pub const NODE: &str = "/dev/uhid";

/// The numbers of the events, from `enum uhid_event_type`.
mod kind {
    pub const DESTROY: u32 = 1;
    pub const START: u32 = 2;
    pub const STOP: u32 = 3;
    pub const OPEN: u32 = 4;
    pub const CLOSE: u32 = 5;
    pub const OUTPUT: u32 = 6;
    pub const GET_REPORT: u32 = 9;
    pub const GET_REPORT_REPLY: u32 = 10;
    pub const CREATE2: u32 = 11;
    pub const INPUT2: u32 = 12;
    pub const SET_REPORT: u32 = 13;
    pub const SET_REPORT_REPLY: u32 = 14;
}

/// Where the parts of an event start. Every event begins with its number in four bytes;
/// the structures behind it are packed, so these follow from the header alone.
mod at {
    pub const BODY: usize = 4;
    // struct uhid_create2_req
    pub const NAME: usize = BODY;
    pub const NAME_LEN: usize = 128;
    pub const PHYS: usize = BODY + 128;
    pub const PHYS_LEN: usize = 64;
    pub const UNIQ: usize = BODY + 128 + 64;
    pub const UNIQ_LEN: usize = 64;
    pub const DESCRIPTOR_LEN: usize = UNIQ + 64;
    pub const BUS: usize = DESCRIPTOR_LEN + 2;
    pub const VENDOR: usize = BUS + 2;
    pub const PRODUCT: usize = VENDOR + 4;
    pub const VERSION: usize = PRODUCT + 4;
    pub const DESCRIPTOR: usize = VERSION + 4 + 4;
    // struct uhid_input2_req
    pub const INPUT_LEN: usize = BODY;
    pub const INPUT: usize = BODY + 2;
    // struct uhid_output_req
    pub const OUTPUT: usize = BODY;
    pub const OUTPUT_LEN: usize = BODY + super::DATA_MOST;
    pub const OUTPUT_KIND: usize = OUTPUT_LEN + 2;
    // struct uhid_get_report_req, uhid_set_report_req and their replies
    pub const REQUEST: usize = BODY;
    pub const REPORT: usize = BODY + 4;
    pub const REPORT_KIND: usize = BODY + 5;
    pub const SET_LEN: usize = BODY + 6;
    pub const SET: usize = BODY + 8;
    pub const ERROR: usize = BODY + 4;
    pub const ANSWER_LEN: usize = BODY + 6;
    pub const ANSWER: usize = BODY + 8;
}

/// The most a report or a descriptor holds (`UHID_DATA_MAX`, `HID_MAX_DESCRIPTOR_SIZE`).
const DATA_MOST: usize = 4096;
/// The size of the largest event, `sizeof(struct uhid_event)`. A read takes one event.
pub const EVENT_MOST: usize = 4380;
/// "Input/output error", the answer to a question a device does not answer.
const EIO: u16 = 5;

/// The kinds of report, from `enum uhid_report_type`.
pub mod report {
    pub const FEATURE: u8 = 0;
    pub const OUTPUT: u8 = 1;
}

/// What a device says it is.
#[derive(Debug, Clone, Copy)]
pub struct Identity<'a> {
    pub name: &'a str,
    /// Where it is plugged in. A device that is not plugged in anywhere can say who made it.
    pub phys: &'a str,
    /// What tells it apart from another of its kind: a serial number or an address.
    pub uniq: &'a str,
    /// The bus it says it is on, by its number in `linux/input.h`.
    pub bus: u16,
    pub vendor: u32,
    pub product: u32,
    pub version: u32,
    /// Its report descriptor.
    pub descriptor: &'a [u8],
}

/// What the kernel tells a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A driver has taken the device on.
    Start,
    Stop,
    /// Somebody reads from it; and nobody does any more.
    Open,
    Close,
    /// A report that was written to the device, with its kind.
    Output {
        data: Vec<u8>,
        kind: u8,
    },
    /// A report is asked for. It wants an answer with the same `request`.
    Get {
        request: u32,
        report: u8,
        kind: u8,
    },
    /// A report is handed over for the device to take. It wants an answer as well.
    Set {
        request: u32,
        report: u8,
        kind: u8,
        data: Vec<u8>,
    },
    /// An event this program has no use for, by its number.
    Other(u32),
}

fn number(event: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(event.get(at..at + 4)?.try_into().ok()?))
}

fn short(event: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(event.get(at..at + 2)?.try_into().ok()?)))
}

/// Read one event as the kernel wrote it. `None` when it is cut short.
pub fn read(event: &[u8]) -> Option<Event> {
    Some(match number(event, 0)? {
        kind::START => Event::Start,
        kind::STOP => Event::Stop,
        kind::OPEN => Event::Open,
        kind::CLOSE => Event::Close,
        kind::OUTPUT => {
            let len = short(event, at::OUTPUT_LEN)?.min(DATA_MOST);
            Event::Output {
                data: event.get(at::OUTPUT..at::OUTPUT + len)?.to_vec(),
                kind: *event.get(at::OUTPUT_KIND)?,
            }
        }
        kind::GET_REPORT => Event::Get {
            request: number(event, at::REQUEST)?,
            report: *event.get(at::REPORT)?,
            kind: *event.get(at::REPORT_KIND)?,
        },
        kind::SET_REPORT => {
            let len = short(event, at::SET_LEN)?.min(DATA_MOST);
            Event::Set {
                request: number(event, at::REQUEST)?,
                report: *event.get(at::REPORT)?,
                kind: *event.get(at::REPORT_KIND)?,
                data: event.get(at::SET..at::SET + len)?.to_vec(),
            }
        }
        other => Event::Other(other),
    })
}

fn event(kind: u32, len: usize) -> Vec<u8> {
    let mut event = vec![0u8; len];
    event[..4].copy_from_slice(&kind.to_le_bytes());
    event
}

/// Put `text` into a field of `len` bytes that ends with a zero byte, as much of it as fits.
fn put_text(event: &mut [u8], at: usize, len: usize, text: &str) {
    let bytes = text.as_bytes();
    let fits = bytes.len().min(len - 1);
    event[at..at + fits].copy_from_slice(&bytes[..fits]);
}

/// The event that makes the device. The kernel takes an event that is shorter than the
/// largest one and reads what is missing as zeros, so only what is used is written.
pub fn create(identity: &Identity) -> Result<Vec<u8>, String> {
    let descriptor = identity.descriptor;
    if descriptor.is_empty() || descriptor.len() > DATA_MOST {
        return Err(format!(
            "a report descriptor of {} bytes cannot be given to the kernel",
            descriptor.len()
        ));
    }
    let mut event = event(kind::CREATE2, at::DESCRIPTOR + descriptor.len());
    put_text(&mut event, at::NAME, at::NAME_LEN, identity.name);
    put_text(&mut event, at::PHYS, at::PHYS_LEN, identity.phys);
    put_text(&mut event, at::UNIQ, at::UNIQ_LEN, identity.uniq);
    event[at::DESCRIPTOR_LEN..at::DESCRIPTOR_LEN + 2]
        .copy_from_slice(&(descriptor.len() as u16).to_le_bytes());
    event[at::BUS..at::BUS + 2].copy_from_slice(&identity.bus.to_le_bytes());
    event[at::VENDOR..at::VENDOR + 4].copy_from_slice(&identity.vendor.to_le_bytes());
    event[at::PRODUCT..at::PRODUCT + 4].copy_from_slice(&identity.product.to_le_bytes());
    event[at::VERSION..at::VERSION + 4].copy_from_slice(&identity.version.to_le_bytes());
    event[at::DESCRIPTOR..].copy_from_slice(descriptor);
    Ok(event)
}

/// The event that takes the device away again.
pub fn destroy() -> Vec<u8> {
    event(kind::DESTROY, at::BODY)
}

/// A report from the device to whoever reads it. Longer than the kernel takes is cut.
pub fn input(report: &[u8]) -> Vec<u8> {
    let report = &report[..report.len().min(DATA_MOST)];
    let mut event = event(kind::INPUT2, at::INPUT + report.len());
    event[at::INPUT_LEN..at::INPUT_LEN + 2].copy_from_slice(&(report.len() as u16).to_le_bytes());
    event[at::INPUT..].copy_from_slice(report);
    event
}

/// The answer to [`Event::Get`]: the report that was asked for, or `None` when the device
/// has no such report, which the asker is told as an error.
pub fn answer(request: u32, report: Option<&[u8]>) -> Vec<u8> {
    let report = report.map(|report| &report[..report.len().min(DATA_MOST)]);
    let mut event = event(kind::GET_REPORT_REPLY, at::ANSWER + report.map_or(0, <[u8]>::len));
    event[at::REQUEST..at::REQUEST + 4].copy_from_slice(&request.to_le_bytes());
    match report {
        Some(report) => {
            event[at::ANSWER_LEN..at::ANSWER_LEN + 2].copy_from_slice(&(report.len() as u16).to_le_bytes());
            event[at::ANSWER..].copy_from_slice(report);
        }
        None => event[at::ERROR..at::ERROR + 2].copy_from_slice(&EIO.to_le_bytes()),
    }
    event
}

/// The answer to [`Event::Set`]: whether the device took the report.
pub fn taken(request: u32, took: bool) -> Vec<u8> {
    let mut event = event(kind::SET_REPORT_REPLY, at::ERROR + 2);
    event[at::REQUEST..at::REQUEST + 4].copy_from_slice(&request.to_le_bytes());
    if !took {
        event[at::ERROR..at::ERROR + 2].copy_from_slice(&EIO.to_le_bytes());
    }
    event
}

/// The file the events go through.
pub trait Device {
    fn write(&mut self, event: &[u8]) -> io::Result<()>;
    /// The next event, or `None` when there is none right now.
    fn read(&mut self) -> io::Result<Option<Vec<u8>>>;
}

/// The kernel's own.
pub struct Node {
    file: File,
    /// Room for the largest event, kept between reads.
    event: Vec<u8>,
}

impl Node {
    pub fn open() -> io::Result<Node> {
        let file = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(NODE)?;
        Ok(Node { file, event: vec![0u8; EVENT_MOST] })
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

impl Device for Node {
    fn write(&mut self, event: &[u8]) -> io::Result<()> {
        // One write is one event: the kernel never takes a part of it.
        self.file.write(event).map(|_| ())
    }

    fn read(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            match self.file.read(&mut self.event) {
                Ok(len) => return Ok(Some(self.event[..len].to_vec())),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The places below were printed by a C program from `linux/uhid.h` of kernel 7.4, with
    // `offsetof` on `struct uhid_event`. They are written out here and not taken from the
    // constants above, so a slip in those shows.

    fn kernel_event(kind: u32) -> Vec<u8> {
        let mut event = vec![0u8; EVENT_MOST];
        event[..4].copy_from_slice(&kind.to_le_bytes());
        event
    }

    #[test]
    fn the_event_that_makes_a_device_is_laid_out_as_the_kernel_reads_it() {
        let descriptor = [0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, 0xc0];
        let identity = Identity {
            name: "A pad",
            phys: "made up",
            uniq: "02:00:00:00:00:01",
            bus: 3,
            vendor: 0x054c,
            product: 0x0ce6,
            version: 0x0100,
            descriptor: &descriptor,
        };
        let event = create(&identity).unwrap();
        assert_eq!(event[..4], 11u32.to_le_bytes());
        assert_eq!(&event[4..9], b"A pad");
        assert!(event[9..132].iter().all(|byte| *byte == 0), "the name ends with zeros");
        assert_eq!(&event[132..139], b"made up");
        assert!(event[139..196].iter().all(|byte| *byte == 0));
        assert_eq!(&event[196..213], b"02:00:00:00:00:01");
        assert_eq!(event[260..262], 7u16.to_le_bytes());
        assert_eq!(event[262..264], 3u16.to_le_bytes());
        assert_eq!(event[264..268], 0x054cu32.to_le_bytes());
        assert_eq!(event[268..272], 0x0ce6u32.to_le_bytes());
        assert_eq!(event[272..276], 0x0100u32.to_le_bytes());
        assert_eq!(event[276..280], [0; 4], "no country");
        assert_eq!(event[280..], descriptor);
        assert!(event.len() <= EVENT_MOST);
    }

    #[test]
    fn a_name_that_is_too_long_is_cut_and_still_ends_with_a_zero() {
        let long = "x".repeat(300);
        let identity = Identity {
            name: &long,
            phys: &long,
            uniq: &long,
            bus: 5,
            vendor: 1,
            product: 2,
            version: 3,
            descriptor: &[0xc0],
        };
        let event = create(&identity).unwrap();
        assert!(event[4..131].iter().all(|byte| *byte == b'x'));
        assert_eq!(event[131], 0);
        assert_eq!((event[132 + 62], event[132 + 63]), (b'x', 0));
        assert_eq!(event[196 + 63], 0);
        assert_eq!(event[262..264], 5u16.to_le_bytes());
        // And a descriptor the kernel would not take is not sent at all.
        assert!(create(&Identity { descriptor: &[], ..identity }).is_err());
        assert!(create(&Identity { descriptor: &[0; 4097], ..identity }).is_err());
    }

    #[test]
    fn reports_and_answers_are_laid_out_as_the_kernel_reads_them() {
        let report = [0x01, 0x80, 0x7f, 0x33];
        let event = input(&report);
        assert_eq!(event[..4], 12u32.to_le_bytes());
        assert_eq!(event[4..6], 4u16.to_le_bytes());
        assert_eq!(event[6..], report);

        let event = answer(0x0102_0304, Some(&[0x09, 0xaa, 0xbb]));
        assert_eq!(event[..4], 10u32.to_le_bytes());
        assert_eq!(event[4..8], 0x0102_0304u32.to_le_bytes());
        assert_eq!(event[8..10], [0, 0], "no error");
        assert_eq!(event[10..12], 3u16.to_le_bytes());
        assert_eq!(event[12..], [0x09, 0xaa, 0xbb]);

        let event = answer(7, None);
        assert_eq!(event[4..8], 7u32.to_le_bytes());
        assert_eq!(event[8..10], 5u16.to_le_bytes(), "an input/output error");
        assert_eq!(event[10..12], [0, 0]);

        let event = taken(9, true);
        assert_eq!(event[..4], 14u32.to_le_bytes());
        assert_eq!(event[4..8], 9u32.to_le_bytes());
        assert_eq!(event[8..10], [0, 0]);
        assert_eq!(taken(9, false)[8..10], 5u16.to_le_bytes());

        assert_eq!(destroy(), 1u32.to_le_bytes());
    }

    #[test]
    fn what_the_kernel_says_is_read_from_where_it_puts_it() {
        assert_eq!(read(&kernel_event(2)), Some(Event::Start));
        assert_eq!(read(&kernel_event(3)), Some(Event::Stop));
        assert_eq!(read(&kernel_event(4)), Some(Event::Open));
        assert_eq!(read(&kernel_event(5)), Some(Event::Close));
        assert_eq!(read(&kernel_event(8)), Some(Event::Other(8)));

        let mut output = kernel_event(6);
        output[4..7].copy_from_slice(&[0x02, 0xff, 0x04]);
        output[4100..4102].copy_from_slice(&3u16.to_le_bytes());
        output[4102] = 1;
        assert_eq!(read(&output), Some(Event::Output { data: vec![0x02, 0xff, 0x04], kind: report::OUTPUT }));

        let mut get = kernel_event(9);
        get[4..8].copy_from_slice(&77u32.to_le_bytes());
        get[8] = 0x20;
        get[9] = 0;
        assert_eq!(read(&get), Some(Event::Get { request: 77, report: 0x20, kind: report::FEATURE }));

        let mut set = kernel_event(13);
        set[4..8].copy_from_slice(&78u32.to_le_bytes());
        set[8] = 0x02;
        set[9] = 1;
        set[10..12].copy_from_slice(&2u16.to_le_bytes());
        set[12..14].copy_from_slice(&[0x02, 0x55]);
        assert_eq!(
            read(&set),
            Some(Event::Set { request: 78, report: 0x02, kind: report::OUTPUT, data: vec![0x02, 0x55] })
        );
    }

    #[test]
    fn an_event_that_is_cut_short_is_not_read() {
        assert_eq!(read(&[]), None);
        assert_eq!(read(&[6, 0, 0]), None);
        // An output event without its length.
        assert_eq!(read(&kernel_event(6)[..4100]), None);
        // A length that is larger than what a report can hold is not followed past the end.
        let mut output = kernel_event(6);
        output[4100..4102].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(matches!(read(&output), Some(Event::Output { data, .. }) if data.len() == 4096));
        let mut set = kernel_event(13);
        set[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(matches!(read(&set), Some(Event::Set { data, .. }) if data.len() == 4096));
        // A report that says it is longer than the event that carries it is not one.
        set[10..12].copy_from_slice(&200u16.to_le_bytes());
        assert_eq!(read(&set[..100]), None);
        assert!(matches!(read(&set[..212]), Some(Event::Set { data, .. }) if data.len() == 200));
    }
}
