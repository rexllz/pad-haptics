//! The sound side of a controller: finding the output of a sound card that is part of the
//! controller, and playing waveforms into chosen channels of it.
//!
//! Some controllers carry their coils as channels of a sound card. PipeWire owns every sound
//! card and mixes what several programs play, so the waveforms go through PipeWire like any
//! other sound, next to what a game plays on the same channels.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crate::json::Json;
use crate::rig::{WAVE_RATE, WaveOut};

/// The programs that come with PipeWire for listing what it knows and for playing. Fixed
/// program names cannot be avoided: both take a PipeWire client, and these are the ones
/// PipeWire ships. They are only named here.
const LISTER: &str = "pw-dump";
const PLAYER: &str = "pw-play";

/// How much the player is asked to take at a time. Short, so that a waveform is not held
/// back; it only sets the pace of the one output it plays on.
const PLAYER_TAKES: &str = "5ms";

/// What the player's stream is told, in PipeWire's own notation.
///
/// - `node.dont-reconnect`, `node.dont-fallback`, `node.dont-move`: the waveform belongs on
///   the controller and nowhere else. When the controller goes away the stream ends; it is
///   never moved to the speakers or to headphones, where it would be a loud hum.
/// - `stream.dont-remix`: every channel goes to the channel of the same name and to no other.
/// - `state.restore-props`, `state.restore-target`: a volume or a target remembered from an
///   earlier run is not applied to it.
const STREAM: &str = "{ node.name = pad-haptics-wave media.name = \"pad-haptics waveform\" \
     node.dont-reconnect = true node.dont-fallback = true node.dont-move = true \
     stream.dont-remix = true state.restore-props = false state.restore-target = false }";

/// One output of the sound system, as PipeWire describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// What PipeWire calls it for as long as it exists.
    pub serial: u64,
    pub name: String,
    /// What every channel is called, in the order of the channels.
    pub channels: Vec<String>,
    /// How far it is turned up as a factor on the samples: 1.0 is all the way. `None` when
    /// PipeWire does not say.
    pub gain: Option<f32>,
    pub muted: bool,
    /// The sound card it belongs to, as a directory under `/sys`.
    pub card: Option<PathBuf>,
}

impl Output {
    /// The volume as a mixer shows it, in percent. Mixers show the cube root of the factor.
    pub fn shown_volume(&self) -> Option<u32> {
        self.gain.map(|gain| (gain.max(0.0).cbrt() * 100.0).round() as u32)
    }
}

fn props(object: &Json) -> Option<&Json> {
    object.at(&["info", "props"])
}

fn is_a(object: &Json, kind: &str) -> bool {
    object.get("type").and_then(Json::text).is_some_and(|t| t.rsplit(':').next() == Some(kind))
}

/// Every output in a listing of PipeWire's objects.
pub fn outputs(listing: &Json) -> Vec<Output> {
    let objects = listing.list();
    let card_of = |device: u64| -> Option<PathBuf> {
        let found = objects
            .iter()
            .find(|o| is_a(o, "Device") && o.get("id").and_then(Json::count) == Some(device))?;
        let path = props(found)?.get("device.sysfs.path")?.text()?;
        // PipeWire leaves out where sysfs is mounted.
        Some(Path::new("/sys").join(path.trim_start_matches('/')))
    };
    let mut found = Vec::new();
    for object in objects.iter().filter(|o| is_a(o, "Node")) {
        let Some(props) = props(object) else {
            continue;
        };
        if props.get("media.class").and_then(Json::text) != Some("Audio/Sink") {
            continue;
        }
        let (Some(id), Some(serial)) =
            (object.get("id").and_then(Json::count), props.get("object.serial").and_then(Json::count))
        else {
            continue;
        };
        let mut ports: Vec<(u64, String)> = objects
            .iter()
            .filter(|o| is_a(o, "Port"))
            .filter_map(|port| {
                let props = self::props(port)?;
                if props.get("node.id").and_then(Json::count) != Some(id)
                    || props.get("port.direction").and_then(Json::text) != Some("in")
                {
                    return None;
                }
                let name = props.get("audio.channel").and_then(Json::text).unwrap_or("?");
                Some((props.get("port.id")?.count()?, name.to_string()))
            })
            .collect();
        ports.sort();
        let settings = object.at(&["info", "params", "Props"]).and_then(|all| all.list().first());
        let gain = settings.and_then(|s| s.get("channelVolumes")).and_then(|volumes| {
            volumes.list().iter().filter_map(Json::number).map(|v| v as f32).reduce(f32::max)
        });
        found.push(Output {
            serial,
            name: props.get("node.name").and_then(Json::text).unwrap_or_default().to_string(),
            channels: ports.into_iter().map(|(_, name)| name).collect(),
            gain,
            muted: settings.and_then(|s| s.get("mute")).and_then(Json::truth).unwrap_or(false),
            card: props.get("device.id").and_then(Json::count).and_then(card_of),
        });
    }
    found
}

/// Everything PipeWire knows right now.
fn listing() -> Result<Json, String> {
    let answer = Command::new(LISTER).stdin(Stdio::null()).stderr(Stdio::null()).output().map_err(|e| {
        format!("cannot start {LISTER}: {e}\nIt comes with PipeWire and tells what outputs there are.")
    })?;
    if !answer.status.success() {
        return Err(format!("{LISTER} failed: is PipeWire running?"));
    }
    let text = String::from_utf8_lossy(&answer.stdout);
    Json::parse(&text).ok_or_else(|| format!("{LISTER} gave an answer that cannot be read"))
}

/// Every output PipeWire has right now.
pub fn list() -> Result<Vec<Output>, String> {
    Ok(outputs(&listing()?))
}

/// The outputs of sound cards that are part of the device at `key`, a directory under `/sys`.
pub fn part_of<'a>(outputs: &'a [Output], key: &Path) -> Vec<&'a Output> {
    outputs.iter().filter(|o| o.card.as_ref().is_some_and(|card| card.starts_with(key))).collect()
}

/// Whether a sound card is part of the device at `key`, as the kernel tells it.
pub fn has_card(key: &Path) -> bool {
    let Ok(parts) = std::fs::read_dir(key) else {
        return false;
    };
    parts.flatten().any(|part| part.path().join("sound").is_dir())
}

/// How much of a waveform is kept waiting for the player, so that it does not run dry when
/// the next piece arrives a little late.
const CUSHION_MS: u32 = 10;
/// With more than this waiting, the waveform is late: the newest piece is cut short until
/// only the cushion waits again. A waveform that arrives late is worse than a gap.
const LATE_MS: u32 = 40;
/// With less than this waiting, the player has run dry or is about to.
const DRY_MS: u32 = 2;
/// What the pipe to the player has to hold: what may wait, and the longest piece that
/// arrives at once (PipeWire hands sound over in pieces of at most this many instants).
const PIPE_HOLDS_MS: u32 = LATE_MS + 50;
/// The most bytes a pipe takes at once or not at all (`PIPE_BUF` in POSIX; 4096 on Linux).
const AT_ONCE: usize = libc::PIPE_BUF;

fn frames_in(ms: u32) -> usize {
    (WAVE_RATE as usize * ms as usize) / 1_000
}

/// The pipe to the player, and what went through it.
struct Feed {
    pipe: Option<File>,
    /// Channels of the output, and for every waveform the channel it is played on.
    channels: usize,
    plays_on: Vec<usize>,
    piece: Vec<u8>,
    played: u64,
    /// Instants that were left out because the player was behind, and silence that was put
    /// in because it had run dry.
    left_out: u64,
    put_in: u64,
    ended: Option<String>,
}

impl Feed {
    /// Take over the writing end of a pipe: it is made large enough and never waits.
    fn new(pipe: File, channels: usize, plays_on: &[usize]) -> io::Result<Feed> {
        let stride = channels * size_of::<f32>();
        let fd = pipe.as_raw_fd();
        // SAFETY: `fd` is the open pipe owned by `pipe`; these calls only change its size
        // and make writes return instead of wait.
        unsafe {
            let wanted = (frames_in(PIPE_HOLDS_MS) * stride).next_power_of_two();
            // A pipe that stays at its usual size only means that more is left out.
            libc::fcntl(fd, libc::F_SETPIPE_SZ, wanted as libc::c_int);
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Feed {
            pipe: Some(pipe),
            channels,
            plays_on: plays_on.to_vec(),
            piece: Vec::with_capacity(AT_ONCE),
            played: 0,
            left_out: 0,
            put_in: 0,
            ended: None,
        })
    }

    fn stride(&self) -> usize {
        self.channels * size_of::<f32>()
    }

    /// Instants the player has not taken yet.
    fn waiting(&self) -> Option<usize> {
        let pipe = self.pipe.as_ref()?;
        let mut bytes: libc::c_int = 0;
        // SAFETY: `FIONREAD` writes one int, the number of unread bytes, to `bytes`.
        let result = unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut bytes) };
        (result == 0 && bytes >= 0).then(|| bytes as usize / self.stride())
    }

    /// Hand whole instants to the pipe, in pieces it takes at once or not at all, so that a
    /// channel can never slip into its neighbour. `waves` is `None` for silence.
    fn hand_over(&mut self, waves: Option<&[f32]>, instants: usize) {
        let stride = self.stride();
        let per_piece = (AT_ONCE / stride).max(1);
        let lanes = self.plays_on.len();
        let mut done = 0;
        while done < instants && self.ended.is_none() {
            let count = per_piece.min(instants - done);
            self.piece.clear();
            self.piece.resize(count * stride, 0);
            if let Some(waves) = waves {
                for instant in 0..count {
                    for (lane, &channel) in self.plays_on.iter().enumerate() {
                        let sample = waves[(done + instant) * lanes + lane];
                        let sample = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
                        let at = instant * stride + channel * size_of::<f32>();
                        self.piece[at..at + size_of::<f32>()].copy_from_slice(&sample.to_ne_bytes());
                    }
                }
            }
            let Some(pipe) = self.pipe.as_mut() else {
                return;
            };
            match pipe.write(&self.piece) {
                Ok(n) if n == self.piece.len() => {
                    if waves.is_some() {
                        self.played += count as u64;
                    } else {
                        self.put_in += count as u64;
                    }
                }
                // Part of a piece was taken, which a pipe does not do for a piece this
                // small. The channels would be out of step from here on: stop.
                Ok(_) => self.end("the pipe took part of a piece"),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if waves.is_some() {
                        self.left_out += count as u64;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => self.end(&format!("{PLAYER} is gone ({e})")),
            }
            done += count;
        }
    }

    fn end(&mut self, why: &str) {
        self.ended = Some(why.to_string());
        self.pipe = None;
    }

    /// One sample for every waveform at every instant.
    fn write(&mut self, samples: &[f32]) {
        let lanes = self.plays_on.len();
        let mut instants = samples.len() / lanes;
        let mut samples = &samples[..instants * lanes];
        if instants == 0 || self.ended.is_some() {
            return;
        }
        match self.waiting() {
            Some(waiting) if waiting < frames_in(DRY_MS) => {
                self.hand_over(None, frames_in(CUSHION_MS) - waiting);
            }
            Some(waiting) if waiting > frames_in(LATE_MS) => {
                let skip = (waiting - frames_in(CUSHION_MS)).min(instants);
                self.left_out += skip as u64;
                samples = &samples[skip * lanes..];
                instants -= skip;
            }
            _ => {}
        }
        self.hand_over(Some(samples), instants);
    }
}

/// Waveforms on their way into chosen channels of one output.
pub struct Player {
    child: Child,
    feed: Feed,
    /// Where the waveforms go, for the record.
    target: String,
}

impl Player {
    /// Start playing on `output`. The first waveform goes to channel `plays_on[0]` of it,
    /// counted from 0, and so on. Every other channel stays silent.
    pub fn start(output: &Output, plays_on: &[usize]) -> Result<Player, String> {
        let channels = output.channels.len();
        let mut seen = vec![false; channels];
        for &channel in plays_on {
            if channel >= channels {
                return Err(format!(
                    "{} has {channels} channels, channel {} was asked for",
                    output.name,
                    channel + 1
                ));
            }
            if std::mem::replace(&mut seen[channel], true) {
                return Err(format!("channel {} of {} was asked for twice", channel + 1, output.name));
            }
        }
        if plays_on.is_empty() {
            return Err("no channel to play on".to_string());
        }
        let mut child = Command::new(PLAYER)
            .args(["--raw", "--format", "f32", "--rate"])
            .arg(WAVE_RATE.to_string())
            .arg("--channels")
            .arg(channels.to_string())
            .arg("--channel-map")
            .arg(output.channels.join(","))
            .arg("--target")
            .arg(output.serial.to_string())
            .args(["--latency", PLAYER_TAKES, "-P", STREAM, "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                format!("cannot start {PLAYER}: {e}\nIt comes with PipeWire and is what plays the waveforms.")
            })?;
        let feed =
            child.stdin.take().ok_or_else(|| format!("{PLAYER} has no input to write to")).and_then(|pipe| {
                Feed::new(File::from(OwnedFd::from(pipe)), channels, plays_on)
                    .map_err(|e| format!("the pipe to {PLAYER} cannot be set up: {e}"))
            });
        match feed {
            Ok(feed) => Ok(Player { child, feed, target: output.name.clone() }),
            Err(problem) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(problem)
            }
        }
    }
}

impl WaveOut for Player {
    fn write(&mut self, samples: &[f32]) {
        self.feed.write(samples);
    }

    fn facts(&self) -> Vec<(String, String)> {
        let feed = &self.feed;
        let seconds = |instants: u64| instants as f64 / f64::from(WAVE_RATE);
        let mut text = format!("{:.1} s played on {}", seconds(feed.played), self.target);
        if feed.left_out > 0 {
            text.push_str(&format!(
                ", {:.2} s left out because the output was behind",
                seconds(feed.left_out)
            ));
        }
        if feed.put_in > 0 {
            text.push_str(&format!(", {:.2} s of silence put in after it ran dry", seconds(feed.put_in)));
        }
        if let Some(why) = &feed.ended {
            text.push_str(&format!("; stopped early: {why}"));
        }
        vec![("Waveform".to_string(), text)]
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Closing the pipe is the end of the sound for the player; it is not waited for.
        self.feed.pipe = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::time::{Duration, Instant};

    use super::*;

    /// A listing with one sound card on a USB device and one on the mainboard. Names, ids
    /// and paths are made up: nothing here is a device the program knows.
    const LISTING: &str = r#"[
      {"id": 40, "type": "PipeWire:Interface:Device", "info": {"props": {
          "device.api": "alsa", "media.class": "Audio/Device",
          "device.sysfs.path": "/devices/pci0000:00/0000:00:14.0/usb3/3-2/3-2:1.0/sound/card4"}}},
      {"id": 41, "type": "PipeWire:Interface:Device", "info": {"props": {
          "device.sysfs.path": "/devices/pci0000:00/0000:00:1f.3/sound/card0"}}},
      {"id": 50, "type": "PipeWire:Interface:Node", "info": {
          "props": {"media.class": "Audio/Sink", "node.name": "quad-out", "device.id": 40, "object.serial": 900},
          "params": {"Props": [{"volume": 1.0, "mute": false, "channelVolumes": [0.064, 0.064, 0.027, 0.064]}]}}},
      {"id": 51, "type": "PipeWire:Interface:Node", "info": {
          "props": {"media.class": "Audio/Sink", "node.name": "board-out", "device.id": 41, "object.serial": "901"},
          "params": {"Props": [{"mute": true, "channelVolumes": [1.0, 1.0]}]}}},
      {"id": 52, "type": "PipeWire:Interface:Node", "info": {
          "props": {"media.class": "Audio/Source", "node.name": "quad-in", "device.id": 40, "object.serial": 902}}},
      {"id": 53, "type": "PipeWire:Interface:Node", "info": {
          "props": {"media.class": "Audio/Sink", "node.name": "made-up-out", "object.serial": 903}}},
      {"id": 60, "type": "PipeWire:Interface:Port", "info": {"props": {
          "node.id": 50, "port.id": 3, "port.direction": "in", "audio.channel": "RR"}}},
      {"id": 61, "type": "PipeWire:Interface:Port", "info": {"props": {
          "node.id": 50, "port.id": 0, "port.direction": "in", "audio.channel": "FL"}}},
      {"id": 62, "type": "PipeWire:Interface:Port", "info": {"props": {
          "node.id": 50, "port.id": 2, "port.direction": "in", "audio.channel": "RL"}}},
      {"id": 63, "type": "PipeWire:Interface:Port", "info": {"props": {
          "node.id": 50, "port.id": 1, "port.direction": "in", "audio.channel": "FR"}}},
      {"id": 64, "type": "PipeWire:Interface:Port", "info": {"props": {
          "node.id": 50, "port.id": 0, "port.direction": "out", "audio.channel": "FL", "port.monitor": true}}},
      {"id": 65, "type": "PipeWire:Interface:Port", "info": {"props": {
          "node.id": 51, "port.id": 0, "port.direction": "in", "audio.channel": "FL"}}},
      {"id": 66, "type": "PipeWire:Interface:Port", "info": {"props": {
          "node.id": 51, "port.id": 1, "port.direction": "in", "audio.channel": "FR"}}},
      {"id": 70, "type": "PipeWire:Interface:Link", "info": {}}
    ]"#;

    #[test]
    fn finds_outputs_with_their_channels_volume_and_card() {
        let found = outputs(&Json::parse(LISTING).unwrap());
        assert_eq!(found.len(), 3, "a source is not an output");
        let quad = &found[0];
        assert_eq!((quad.serial, quad.name.as_str()), (900, "quad-out"));
        assert_eq!(quad.channels, ["FL", "FR", "RL", "RR"], "in the order of the channels, without monitors");
        assert_eq!(quad.gain, Some(0.064));
        assert_eq!(quad.shown_volume(), Some(40));
        assert!(!quad.muted);
        assert_eq!(
            quad.card.as_deref(),
            Some(Path::new("/sys/devices/pci0000:00/0000:00:14.0/usb3/3-2/3-2:1.0/sound/card4"))
        );
        let board = &found[1];
        assert_eq!((board.serial, board.channels.len(), board.muted), (901, 2, true));
        assert_eq!(board.shown_volume(), Some(100));
        let made_up = &found[2];
        assert_eq!((made_up.card.clone(), made_up.gain, made_up.channels.len()), (None, None, 0));
    }

    #[test]
    fn an_output_is_part_of_the_device_its_card_hangs_off() {
        let found = outputs(&Json::parse(LISTING).unwrap());
        let of =
            |key: &str| -> Vec<u64> { part_of(&found, Path::new(key)).iter().map(|o| o.serial).collect() };
        assert_eq!(of("/sys/devices/pci0000:00/0000:00:14.0/usb3/3-2"), [900]);
        // Another device whose name only starts the same.
        assert_eq!(of("/sys/devices/pci0000:00/0000:00:14.0/usb3/3-20"), Vec::<u64>::new());
        assert_eq!(of("/sys/devices/pci0000:00/0000:00:14.0/usb3/3"), Vec::<u64>::new());
        assert_eq!(of("/sys/devices/pci0000:00/0000:00:1f.3"), [901]);
    }

    #[test]
    fn a_listing_of_something_else_has_no_outputs() {
        assert!(outputs(&Json::parse("{}").unwrap()).is_empty());
        assert!(
            outputs(
                &Json::parse("[1, \"x\", {\"type\": 7}, {\"type\": \"PipeWire:Interface:Node\"}]").unwrap()
            )
            .is_empty()
        );
    }

    #[test]
    fn a_card_is_seen_under_its_device() {
        let root = std::env::temp_dir().join(format!("pad-haptics-sound-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("with/9-9:1.0/sound/card7")).unwrap();
        std::fs::create_dir_all(root.join("without/9-8:1.0/input")).unwrap();
        assert!(has_card(&root.join("with")));
        assert!(!has_card(&root.join("without")));
        assert!(!has_card(&root.join("missing")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn quad() -> Output {
        Output {
            serial: 1,
            name: "quad-out".to_string(),
            channels: ["FL", "FR", "RL", "RR"].map(String::from).to_vec(),
            gain: None,
            muted: false,
            card: None,
        }
    }

    #[test]
    fn channels_that_are_not_there_are_refused_before_anything_starts() {
        assert!(Player::start(&quad(), &[2, 4]).is_err_and(|e| e.contains("channel 5")));
        assert!(Player::start(&quad(), &[2, 2]).is_err_and(|e| e.contains("twice")));
        assert!(Player::start(&quad(), &[]).is_err());
    }

    #[test]
    fn the_stream_is_told_to_stay_on_its_output() {
        // What keeps a waveform out of the speakers when the controller goes away.
        for word in ["node.dont-reconnect = true", "node.dont-fallback = true", "node.dont-move = true"] {
            assert!(STREAM.contains(word), "{word}");
        }
        assert!(STREAM.contains("stream.dont-remix = true"), "and out of the other channels");
        assert!(STREAM.contains("state.restore-target = false"));
    }

    #[test]
    fn times_are_counted_in_instants() {
        assert_eq!(frames_in(10), 480);
        assert_eq!(frames_in(CUSHION_MS) * 4 * size_of::<f32>(), 7_680);
        // The pipe holds what may wait and the longest piece that arrives at once.
        assert!(frames_in(PIPE_HOLDS_MS) >= frames_in(LATE_MS) + 2_048);
    }

    /// A feed for an output with four channels whose waveforms go to the third and fourth,
    /// and the other end of its pipe.
    fn feed() -> (Feed, File) {
        let mut ends = [0 as libc::c_int; 2];
        // SAFETY: `pipe2` fills the two descriptors, which are then owned by the two files.
        let (reading, writing) = unsafe {
            // Neither end ever waits: a test that asks for more than was written fails at once.
            assert_eq!(libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK), 0);
            (File::from(OwnedFd::from_raw_fd(ends[0])), File::from(OwnedFd::from_raw_fd(ends[1])))
        };
        (Feed::new(writing, 4, &[2, 3]).unwrap(), reading)
    }

    /// Take `instants` out of the pipe, every channel on its own.
    fn take(reading: &mut File, instants: usize) -> Vec<Vec<f32>> {
        let mut bytes = vec![0u8; instants * 16];
        reading.read_exact(&mut bytes).expect("less waits in the pipe than the test asks for");
        let mut lanes = vec![Vec::new(); 4];
        for (i, sample) in bytes.as_chunks::<4>().0.iter().enumerate() {
            lanes[i % 4].push(f32::from_ne_bytes(*sample));
        }
        lanes
    }

    /// `instants` of two waveforms that are told apart by their values.
    fn two_waves(instants: usize, from: usize) -> Vec<f32> {
        (from..from + instants).flat_map(|i| [0.5 + i as f32 * 1e-6, -0.25 - i as f32 * 1e-6]).collect()
    }

    #[test]
    fn a_waveform_goes_to_its_channels_after_a_cushion_of_silence() {
        let (mut feed, mut reading) = feed();
        feed.write(&two_waves(1_000, 0));
        assert_eq!(feed.waiting(), Some(480 + 1_000));
        let cushion = take(&mut reading, 480);
        assert!(cushion.iter().all(|lane| lane.iter().all(|s| *s == 0.0)), "the pipe was dry: silence first");
        let heard = take(&mut reading, 1_000);
        assert!(heard[0].iter().chain(&heard[1]).all(|s| *s == 0.0), "the first two channels stay silent");
        assert_eq!(heard[2][0], 0.5);
        assert_eq!(heard[2][999], 0.5 + 999.0 * 1e-6);
        assert_eq!(heard[3][0], -0.25);
        assert_eq!(heard[3][999], -0.25 - 999.0 * 1e-6);
        assert_eq!((feed.played, feed.put_in, feed.left_out), (1_000, 480, 0));
    }

    #[test]
    fn while_enough_is_waiting_nothing_is_put_in_or_left_out() {
        let (mut feed, mut reading) = feed();
        feed.write(&two_waves(1_024, 0));
        // The player takes all but a little, as it does between two pieces.
        take(&mut reading, 480 + 1_024 - 300);
        feed.write(&two_waves(1_024, 1_024));
        let heard = take(&mut reading, 300 + 1_024);
        assert_eq!(heard[2][299], 0.5 + 1_023.0 * 1e-6, "the first piece ends");
        assert_eq!(heard[2][300], 0.5 + 1_024.0 * 1e-6, "and the second follows without a gap");
        assert_eq!((feed.played, feed.put_in, feed.left_out), (2_048, 480, 0));
    }

    #[test]
    fn a_feed_that_ran_dry_gets_its_cushion_back() {
        let (mut feed, mut reading) = feed();
        feed.write(&two_waves(100, 0));
        take(&mut reading, 480 + 100);
        feed.write(&two_waves(100, 100));
        assert_eq!(feed.waiting(), Some(480 + 100));
        // Almost dry counts as dry: the cushion is filled up, not doubled.
        take(&mut reading, 480 + 100 - 50);
        feed.write(&two_waves(100, 200));
        assert_eq!(feed.waiting(), Some(480 + 100));
        assert_eq!(feed.put_in, 480 + 480 + 430);
    }

    #[test]
    fn a_waveform_that_is_late_is_cut_short() {
        let (mut feed, mut reading) = feed();
        // The player takes nothing: more and more waits.
        feed.write(&two_waves(1_024, 0));
        feed.write(&two_waves(1_024, 1_024));
        assert_eq!(feed.waiting(), Some(480 + 2_048), "not late yet when the second piece came");
        assert_eq!(feed.left_out, 0);
        // 2528 wait, 1920 may: all but the cushion of what waits is left out of the next piece.
        feed.write(&two_waves(2_048, 2_048));
        assert_eq!(feed.left_out, 2_048, "the whole piece: it is shorter than what is too much");
        assert_eq!(feed.waiting(), Some(480 + 2_048));
        take(&mut reading, 480 + 2_048 - 2_000);
        // 2000 wait: 1520 too many.
        feed.write(&two_waves(2_048, 4_096));
        assert_eq!(feed.left_out, 2_048 + 1_520);
        let heard = take(&mut reading, 2_000 + 528);
        assert_eq!(heard[2][1_999], 0.5 + 2_047.0 * 1e-6);
        assert_eq!(heard[2][2_000], 0.5 + (4_096.0 + 1_520.0) * 1e-6, "the newest part is what is kept");
    }

    #[test]
    fn a_full_pipe_never_makes_the_feed_wait() {
        let (mut feed, mut reading) = feed();
        let started = Instant::now();
        for piece in 0..200 {
            feed.write(&two_waves(1_024, piece * 1_024));
        }
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        let waiting = feed.waiting().unwrap();
        assert!(waiting <= 480 + 2 * 1_024 + 1_024, "{waiting} wait");
        assert_eq!(feed.played + feed.left_out, 200 * 1_024);
        assert!(feed.ended.is_none());
        // What waits is whole instants with the waveforms on their channels.
        let heard = take(&mut reading, waiting);
        assert!(heard[0].iter().chain(&heard[1]).all(|s| *s == 0.0));
        assert!(heard[2][480..].iter().all(|s| *s >= 0.5) && heard[3][480..].iter().all(|s| *s <= -0.25));
    }

    #[test]
    fn a_pipe_that_is_full_loses_what_does_not_fit_and_goes_on() {
        let (mut feed, mut reading) = feed();
        // SAFETY: asks how much the pipe holds, which changes nothing.
        let holds = unsafe { libc::fcntl(reading.as_raw_fd(), libc::F_GETPIPE_SZ) };
        assert!(holds > 0);
        // More at once than the pipe holds, which the program itself never writes.
        let much = 2 * holds as usize / 16;
        feed.write(&two_waves(much, 0));
        assert!(feed.ended.is_none(), "a full pipe is not a player that is gone: {:?}", feed.ended);
        assert!(feed.played > 0 && feed.left_out > 0, "{} played, {} left out", feed.played, feed.left_out);
        assert_eq!(feed.played + feed.left_out, much as u64);
        // What was taken is whole, and once it is read waveforms arrive again.
        let waiting = feed.waiting().unwrap();
        assert_eq!(waiting as u64, 480 + feed.played);
        let heard = take(&mut reading, waiting);
        assert!(heard[2][480..].iter().all(|s| *s >= 0.5) && heard[3][480..].iter().all(|s| *s <= -0.25));
        let played = feed.played;
        feed.write(&two_waves(100, much));
        assert_eq!(feed.played, played + 100);
    }

    #[test]
    fn a_feed_ends_when_the_player_is_gone() {
        let (mut feed, reading) = feed();
        feed.write(&two_waves(100, 0));
        drop(reading);
        feed.write(&two_waves(100, 100));
        assert!(feed.ended.as_deref().is_some_and(|why| why.contains("is gone")), "{:?}", feed.ended);
        let played = feed.played;
        feed.write(&two_waves(100, 200));
        assert_eq!(feed.played, played, "nothing more is written");
    }

    #[test]
    fn samples_out_of_range_are_brought_back() {
        let (mut feed, mut reading) = feed();
        feed.write(&[7.0, -7.0, f32::NAN, f32::INFINITY, 0.25, -0.25, 0.9]);
        assert_eq!(feed.played, 3, "half an instant at the end is not written");
        take(&mut reading, 480);
        let heard = take(&mut reading, 3);
        assert_eq!(heard[2], [1.0, 0.0, 0.25]);
        assert_eq!(heard[3], [-1.0, 0.0, -0.25]);
    }

    // ---- With the sound system itself. Not run by `cargo test`: it needs PipeWire and adds
    // an output to it for a few seconds. Run it by hand:
    //     cargo test -p pad-haptics live_ -- --ignored --nocapture

    use std::sync::{Arc, Mutex};
    use std::thread;

    /// An output with four channels that plays nowhere. It is gone when this is dropped:
    /// PipeWire removes what a program made when the program leaves.
    struct TestOutput {
        cli: Child,
        output: Output,
    }

    impl TestOutput {
        fn create(name: &str) -> TestOutput {
            let cli = Command::new("pw-cli")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("pw-cli comes with PipeWire");
            // Owned from here on, so that the program is ended whatever happens next.
            let mut made = TestOutput { cli, output: quad() };
            writeln!(
                made.cli.stdin.as_mut().unwrap(),
                "create-node adapter {{ factory.name=support.null-audio-sink node.name={name} \
                 node.description=\"pad-haptics test, plays nowhere\" media.class=Audio/Sink \
                 audio.position=[FL FR RL RR] }}"
            )
            .unwrap();
            let start = Instant::now();
            loop {
                // The output is listed a moment before its channels are.
                if let Some(output) =
                    list().unwrap().into_iter().find(|o| o.name == name && o.channels.len() == 4)
                {
                    made.output = output;
                    return made;
                }
                assert!(start.elapsed() < Duration::from_secs(5), "the test output did not appear");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    impl Drop for TestOutput {
        fn drop(&mut self) {
            self.cli.stdin = None;
            let _ = self.cli.kill();
            let _ = self.cli.wait();
        }
    }

    /// The samples of one piece, and when it was read.
    type Piece = (Instant, Vec<f32>);

    /// What arrives at an output, with the time every piece was read.
    struct Heard {
        child: Child,
        pieces: Arc<Mutex<Vec<Piece>>>,
    }

    impl Heard {
        fn start(output: &Output) -> Heard {
            let mut child = Command::new("pw-record")
                .args(["--raw", "--format", "f32", "--rate", "48000", "--channels"])
                .arg(output.channels.len().to_string())
                .arg("--channel-map")
                .arg(output.channels.join(","))
                .arg("--target")
                .arg(output.serial.to_string())
                .args(["-P", "{ stream.capture.sink = true node.name = pad-haptics-test-ear }", "-"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut sound = child.stdout.take().unwrap();
            let pieces = Arc::new(Mutex::new(Vec::new()));
            let into = Arc::clone(&pieces);
            thread::spawn(move || {
                let mut left: Vec<u8> = Vec::new();
                let mut buffer = [0u8; 65_536];
                while let Ok(n) = sound.read(&mut buffer) {
                    if n == 0 {
                        break;
                    }
                    left.extend_from_slice(&buffer[..n]);
                    let whole = left.len() / 4 * 4;
                    let samples: Vec<f32> =
                        left[..whole].as_chunks::<4>().0.iter().map(|b| f32::from_ne_bytes(*b)).collect();
                    left.drain(..whole);
                    into.lock().unwrap().push((Instant::now(), samples));
                }
            });
            Heard { child, pieces }
        }

        /// Every channel on its own, and the time the first sample that is not silence was read.
        fn end(mut self, channels: usize) -> (Vec<Vec<f32>>, Option<Instant>) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let pieces = self.pieces.lock().unwrap();
            let mut lanes = vec![Vec::new(); channels];
            let mut first = None;
            let mut count = 0usize;
            for (at, samples) in pieces.iter() {
                for &sample in samples {
                    if sample != 0.0 && first.is_none() {
                        first = Some(*at);
                    }
                    lanes[count % channels].push(sample);
                    count += 1;
                }
            }
            (lanes, first)
        }
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0, |peak, s| peak.max(s.abs()))
    }

    /// Stretches of silence inside what was heard, between the first and the last sample
    /// that is not silence, in instants.
    fn gaps(samples: &[f32], shortest: usize) -> Vec<usize> {
        let first = samples.iter().position(|s| *s != 0.0);
        let last = samples.iter().rposition(|s| *s != 0.0);
        let (Some(first), Some(last)) = (first, last) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut run = 0;
        for sample in &samples[first..=last] {
            if *sample == 0.0 {
                run += 1;
            } else {
                if run >= shortest {
                    found.push(run);
                }
                run = 0;
            }
        }
        found
    }

    /// Write `seconds` of two tones the way sound arrives from a recorder: a piece of
    /// `at_once` instants, then a wait until the next one is due.
    fn play_tones(player: &mut Player, seconds: f32, at_once: usize, phase: &mut usize) {
        let start = Instant::now();
        let total = (seconds * WAVE_RATE as f32) as usize;
        let mut done = 0;
        while done < total {
            let count = at_once.min(total - done);
            let mut piece = Vec::with_capacity(count * 2);
            for i in 0..count {
                let t = (*phase + i) as f32 / WAVE_RATE as f32;
                // An offset keeps both away from an exact zero, so that silence is only
                // ever silence that was put in.
                piece.push(0.5 * (std::f32::consts::TAU * 100.0 * t).sin() + 0.001);
                piece.push(0.25 * (std::f32::consts::TAU * 200.0 * t).sin() + 0.001);
            }
            *phase += count;
            done += count;
            player.write(&piece);
            let due = Duration::from_secs_f64(done as f64 / f64::from(WAVE_RATE));
            thread::sleep(due.saturating_sub(start.elapsed()));
        }
    }

    #[test]
    #[ignore = "needs PipeWire and adds an output to it for a few seconds"]
    fn live_waveforms_reach_their_channels_and_no_other() {
        let sink = TestOutput::create("pad-haptics-test-out");
        assert_eq!(sink.output.channels, ["FL", "FR", "RL", "RR"]);
        let heard = Heard::start(&sink.output);
        thread::sleep(Duration::from_millis(500));
        let mut player = Player::start(&sink.output, &[2, 3]).unwrap();
        thread::sleep(Duration::from_millis(500));

        let mut phase = 0;
        let first_write = Instant::now();
        // Two seconds in pieces as a recorder hands them over, a pause as when nothing
        // plays, and two more seconds.
        play_tones(&mut player, 2.0, 1_024, &mut phase);
        thread::sleep(Duration::from_millis(1_000));
        let second_write = Instant::now();
        play_tones(&mut player, 2.0, 1_024, &mut phase);
        thread::sleep(Duration::from_millis(400));
        let facts = player.facts();
        let (lanes, first_heard) = heard.end(4);

        println!("{}", facts[0].1);
        println!("heard {:.2} s on four channels", lanes[0].len() as f32 / WAVE_RATE as f32);
        println!("peaks: {:?}", lanes.iter().map(|lane| peak(lane)).collect::<Vec<f32>>());
        let first_heard = first_heard.expect("something arrived");
        println!("from the first write to the first sample heard: {:?}", first_heard - first_write);
        let all_gaps = gaps(&lanes[2], 48);
        println!(
            "stretches of silence inside it, in ms: {:?}",
            all_gaps.iter().map(|g| g / 48).collect::<Vec<_>>()
        );
        let _ = second_write;

        assert_eq!(peak(&lanes[0]), 0.0, "nothing on the first channel");
        assert_eq!(peak(&lanes[1]), 0.0, "nothing on the second channel");
        assert!((peak(&lanes[2]) - 0.501).abs() < 0.01, "the first waveform on the third channel");
        assert!((peak(&lanes[3]) - 0.251).abs() < 0.01, "the second waveform on the fourth channel");
        assert!(player.feed.ended.is_none());
        assert!(first_heard - first_write < Duration::from_millis(150), "late");
        // The pause is one stretch of silence; everything else plays through.
        assert_eq!(all_gaps.len(), 1, "{all_gaps:?}");
        let not_silence = lanes[2].iter().filter(|s| **s != 0.0).count() as f32 / WAVE_RATE as f32;
        assert!((not_silence - 4.0).abs() < 0.05, "{not_silence} s of 4 s arrived");
    }

    #[test]
    #[ignore = "needs PipeWire and adds an output to it for a few seconds"]
    fn live_a_waveform_ends_with_its_output_and_goes_nowhere_else() {
        let sink = TestOutput::create("pad-haptics-test-gone");
        let mut player = Player::start(&sink.output, &[2, 3]).unwrap();
        // Silence only: if the stream were moved to the speakers, nothing would be heard.
        let silence = vec![0.0f32; 2 * 1_024];
        for _ in 0..20 {
            player.write(&silence);
            thread::sleep(Duration::from_millis(21));
        }
        let ours = |listing: &Json| -> Vec<String> {
            let nodes: Vec<&Json> = listing
                .list()
                .iter()
                .filter(|o| {
                    is_a(o, "Node")
                        && props(o).and_then(|p| p.get("node.name")).and_then(Json::text)
                            == Some("pad-haptics-wave")
                })
                .collect();
            let ids: Vec<u64> = nodes.iter().filter_map(|n| n.get("id").and_then(Json::count)).collect();
            listing
                .list()
                .iter()
                .filter(|o| is_a(o, "Link"))
                .filter_map(|link| {
                    let info = link.get("info")?;
                    let from = info.get("output-node-id")?.count()?;
                    let to = info.get("input-node-id")?.count()?;
                    ids.contains(&from).then(|| format!("linked to node {to}"))
                })
                .chain(nodes.iter().map(|_| "exists".to_string()))
                .collect()
        };
        let before = ours(&listing().unwrap());
        println!("while the output is there: {before:?}");
        // The stream has every channel of the output, the silent ones too.
        assert_eq!(
            before.iter().filter(|line| line.starts_with("linked")).count(),
            4,
            "one link for each channel"
        );
        assert_eq!(before.iter().filter(|line| *line == "exists").count(), 1);

        drop(sink);
        for _ in 0..50 {
            player.write(&silence);
            thread::sleep(Duration::from_millis(21));
        }
        let after = ours(&listing().unwrap());
        println!("after the output went away: {after:?}; {}", player.facts()[0].1);
        assert!(after.is_empty(), "the stream is gone and linked to nothing");
        assert!(player.feed.ended.is_some(), "and the player has noticed");
    }
}
