//! A four-motor controller as a [`Rig`]: its four motors over the vendor channel, and the same
//! controller's kernel rumble next to them for comparison.

use std::time::{Duration, Instant};

use haptic_signal::{Place, Takes};
use quad_proto::profile::{PROFILE_LEN, Profile};
use quad_proto::{KeyState, Motors, Reply, Request, Status, Store};

use super::{AXES, Area, Link, axes_of, is_channel, strength};
use crate::discover::Pad;
use crate::journal::Journal;
use crate::magnitude;
use crate::rig::{Actuator, KERNEL_ACTUATORS, KERNEL_EFFECT_MS, Pressed, Rig, Sensors, presses_of};

const GROUP: &str = "Vendor channel (four motors)";

/// One motor at every place of the shared signal, so each carries its own place.
const ACTUATORS: [Actuator; 4] = [
    actuator("left-grip", "Left grip", &[Place::LeftGrip]),
    actuator("right-grip", "Right grip", &[Place::RightGrip]),
    actuator("left-trigger", "Left trigger", &[Place::LeftTrigger]),
    actuator("right-trigger", "Right trigger", &[Place::RightTrigger]),
];

const fn actuator(id: &'static str, label: &'static str, carries: &'static [Place]) -> Actuator {
    Actuator { id, label, place: id, group: GROUP, carries, takes: Takes::Strength }
}

/// How often the sticks, triggers and buttons are read for display.
const KEYS_EVERY: Duration = Duration::from_millis(100);
/// How often the battery is asked for.
const STATUS_EVERY: Duration = Duration::from_secs(30);
/// Sensor readings older than this are not shown.
const KEYS_FRESH: Duration = Duration::from_secs(1);

pub struct QuadRig {
    link: Link,
    /// What was read once when the channel was opened.
    fixed: Vec<(String, String)>,
    status: Option<Status>,
    keys: Option<(KeyState, Instant)>,
    asked_keys: Option<Instant>,
    asked_status: Instant,
    vendor: Motors,
    kernel: (u8, u8),
}

/// Open `pad` as a four-motor rig. `None` when it has no channel of this protocol.
pub fn open(pad: &Pad, journal: &Journal) -> Option<Result<QuadRig, String>> {
    let channel = pad.channels.iter().find(|c| is_channel(c))?;
    Some(Link::connect(pad, channel, || journal.clone()).and_then(QuadRig::start))
}

impl QuadRig {
    /// Read what the controller says about itself. Nothing is ever sent to the motors of a
    /// controller that does not answer here.
    pub fn start(mut link: Link) -> Result<QuadRig, String> {
        link.quiet_polls = true;
        let firmware = link.firmware()?;
        let Some(status) = link.status()? else {
            return Err(format!("{} does not answer on its vendor channel.", link.title));
        };
        let mut fixed = Vec::new();
        if let Some(f) = firmware {
            fixed.push(("Firmware".to_string(), format!("{}.{}.{}", f.major, f.minor, f.local)));
        }
        if let Some(data) = link.read_area(Area::Store(Store::Profile), PROFILE_LEN)?
            && let Some(v) = Profile(&data).vibration()
        {
            fixed.push(("Vibration mode".to_string(), v.mode.describe().to_string()));
            fixed.push((
                "Stored strength, 0 to 4".to_string(),
                format!(
                    "grips {} and {}, triggers {} and {}",
                    v.left_grip_level, v.right_grip_level, v.left_trigger_level, v.right_trigger_level
                ),
            ));
        }
        Ok(QuadRig {
            link,
            fixed,
            status: Some(status),
            keys: None,
            asked_keys: None,
            asked_status: Instant::now(),
            vendor: Motors::OFF,
            kernel: (0, 0),
        })
    }
}

impl Rig for QuadRig {
    fn title(&self) -> String {
        self.link.title.clone()
    }

    fn actuators(&self) -> Vec<Actuator> {
        let mut all = ACTUATORS.to_vec();
        if self.link.has_kernel_rumble() {
            all.extend(KERNEL_ACTUATORS);
        }
        all
    }

    fn apply(&mut self, levels: &[u8]) -> Result<(), String> {
        let expected = self.actuators().len();
        if levels.len() != expected {
            return Err(format!("this controller has {expected} channels, {} were given", levels.len()));
        }
        let motors = Motors {
            left_grip: strength(levels[0]),
            right_grip: strength(levels[1]),
            left_trigger: strength(levels[2]),
            right_trigger: strength(levels[3]),
        };
        if motors != self.vendor {
            self.link.vibrate(motors, "page")?;
            self.vendor = motors;
        }
        if let &[strong, weak] = &levels[4..]
            && (strong, weak) != self.kernel
        {
            if strong == 0 && weak == 0 {
                self.link.kernel_stop();
            } else {
                self.link.kernel_play(magnitude(strong), magnitude(weak), KERNEL_EFFECT_MS)?;
            }
            self.kernel = (strong, weak);
        }
        Ok(())
    }

    fn renew(&mut self) -> Result<(), String> {
        if !self.vendor.is_off() {
            self.link.vibrate(self.vendor, "again")?;
        }
        let (strong, weak) = self.kernel;
        if strong != 0 || weak != 0 {
            self.link.kernel_play(magnitude(strong), magnitude(weak), KERNEL_EFFECT_MS)?;
        }
        Ok(())
    }

    fn stop(&mut self) {
        // Nothing is written to a controller whose motors were never started.
        if self.link.motors_may_run() {
            let _ = self.link.stop_motors();
        }
        self.vendor = Motors::OFF;
        self.kernel = (0, 0);
    }

    fn rest(&mut self) -> Result<String, String> {
        // Here the motors are told also when this program never started them: another one
        // may have, and ended before it could stop them.
        let took = self.link.stop_motors();
        self.vendor = Motors::OFF;
        self.kernel = (0, 0);
        if took {
            Ok("its four motors were told to stop".to_string())
        } else {
            Err("the word to stop did not reach it".to_string())
        }
    }

    fn poll(&mut self, budget: Duration) -> Result<(), String> {
        let end = Instant::now() + budget;
        if self.asked_keys.is_none_or(|at| at.elapsed() >= KEYS_EVERY) {
            self.link.keep_listening()?;
            self.link.send(Request::KeyState, "")?;
            self.asked_keys = Some(Instant::now());
        }
        if self.asked_status.elapsed() >= STATUS_EVERY {
            self.link.send(Request::Status, "")?;
            self.asked_status = Instant::now();
        }
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.link.next(left) {
                Some(Reply::KeyState(keys)) => self.keys = Some((keys, Instant::now())),
                Some(Reply::Status(status)) => self.status = Some(status),
                Some(_) => {}
                None => break,
            }
        }
        Ok(())
    }

    fn facts(&self) -> Vec<(String, String)> {
        let mut facts = Vec::new();
        if let Some(s) = self.status {
            let power = if s.charge_state == 0 { "on battery" } else { "charging" };
            facts.push(("Battery".to_string(), format!("{} %, {power}", s.battery)));
        }
        facts.extend(self.fixed.iter().cloned());
        let flag = self.link.last_vibration_flag.map_or(String::new(), |f| format!(", last flag {f:#04x}"));
        facts.push((
            "Vibration commands".to_string(),
            format!(
                "{} sent, {} answered by the controller{flag}",
                self.link.vibrations_sent, self.link.vibrations_answered
            ),
        ));
        facts
    }

    fn sensors(&self) -> Option<Sensors> {
        let (keys, at) = self.keys?;
        (at.elapsed() < KEYS_FRESH).then(|| Sensors {
            axes: AXES.iter().copied().zip(axes_of(&keys.raw)).collect(),
            buttons: keys.raw.pressed(),
        })
    }

    fn presses(&mut self) -> Result<Pressed, String> {
        presses_of(self.link.input.as_deref().ok_or("its buttons cannot be seen")?)
    }

    fn game(&mut self, now: Instant) -> Option<[bool; 4]> {
        // A game reaches this controller as an Xbox pad, which has two motors and both in
        // the grips. The triggers are out of its reach, so they stay with whoever fills in.
        let rumbles = self.link.game_rumbles(now)?;
        Some([rumbles, rumbles, false, false])
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Model, assert_only_cleared_frames, fake_link, vibrations};
    use super::*;

    fn motors(left_grip: u8, right_grip: u8, left_trigger: u8, right_trigger: u8) -> Motors {
        Motors { left_grip, right_grip, left_trigger, right_trigger }
    }

    #[test]
    fn drives_each_motor_by_its_own_channel() {
        let (link, state) = fake_link(Model::HEALTHY, true);
        let mut rig = QuadRig::start(link).unwrap();
        let ids: Vec<&str> = rig.actuators().iter().map(|a| a.id).collect();
        assert_eq!(
            ids,
            ["left-grip", "right-grip", "left-trigger", "right-trigger", "kernel-strong", "kernel-weak"]
        );
        assert!(vibrations(&state).is_empty(), "opening must not touch the motors");

        rig.apply(&[0, 0, 100, 0, 0, 0]).unwrap();
        assert_eq!(state.borrow().motors, motors(0, 0, 255, 0));
        rig.apply(&[0, 0, 100, 0, 0, 0]).unwrap();
        assert_eq!(vibrations(&state).len(), 2, "an unchanged level is not sent again");
        rig.apply(&[40, 0, 0, 20, 0, 0]).unwrap();
        assert_eq!(state.borrow().motors, motors(102, 0, 0, 51));

        rig.apply(&[0, 0, 0, 0, 50, 100]).unwrap();
        assert_eq!(state.borrow().motors, Motors::OFF);
        assert_eq!(state.borrow().kernel, (32_768, 65_535));
        rig.stop();
        assert_eq!(state.borrow().kernel, (0, 0));
        assert_eq!(vibrations(&state).last(), Some(&Motors::OFF));
        assert_only_cleared_frames(&state);
    }

    #[test]
    fn stopping_motors_that_never_ran_writes_nothing() {
        let (link, state) = fake_link(Model::HEALTHY, true);
        let mut rig = QuadRig::start(link).unwrap();
        rig.stop();
        drop(rig);
        assert!(vibrations(&state).is_empty());

        // One stop is enough: closing after it adds nothing.
        let (link, state) = fake_link(Model::HEALTHY, true);
        let mut rig = QuadRig::start(link).unwrap();
        rig.apply(&[0, 0, 0, 70, 0, 0]).unwrap();
        rig.stop();
        let sent = vibrations(&state).len();
        rig.stop();
        drop(rig);
        assert_eq!(vibrations(&state).len(), sent);
        assert_eq!(vibrations(&state).last(), Some(&Motors::OFF));
    }

    #[test]
    fn has_only_the_vendor_motors_without_kernel_rumble() {
        let (link, _state) = fake_link(Model::HEALTHY, false);
        let mut rig = QuadRig::start(link).unwrap();
        assert_eq!(rig.actuators().len(), 4);
        assert!(rig.apply(&[0, 0, 0, 0, 10, 10]).is_err());
        rig.apply(&[10, 0, 0, 0]).unwrap();
    }

    #[test]
    fn renew_says_the_same_again_and_nothing_when_off() {
        let (link, state) = fake_link(Model::HEALTHY, true);
        let mut rig = QuadRig::start(link).unwrap();
        rig.renew().unwrap();
        assert!(vibrations(&state).is_empty(), "there is nothing to say again");
        rig.apply(&[0, 0, 0, 70, 30, 0]).unwrap();
        let sent = vibrations(&state).len();
        state.borrow_mut().kernel = (0, 0);
        rig.renew().unwrap();
        assert_eq!(vibrations(&state).len(), sent * 2);
        assert_eq!(vibrations(&state).last(), Some(&motors(0, 0, 0, 179)));
        assert_eq!(state.borrow().kernel, (19_661, 0), "the kernel effect is started again too");
        assert_only_cleared_frames(&state);
    }

    #[test]
    fn every_motor_carries_its_own_place_and_the_triggers_are_reported() {
        let (link, _state) = fake_link(Model::HEALTHY, false);
        let mut rig = QuadRig::start(link).unwrap();
        for actuator in rig.actuators() {
            assert_eq!(actuator.carries, [Place::from_id(actuator.place).unwrap()]);
        }
        rig.poll(Duration::from_millis(10)).unwrap();
        assert_eq!(rig.sensors().unwrap().triggers(), Some([0, 0]));
    }

    #[test]
    fn a_silent_controller_is_refused_before_any_motor_command() {
        let (link, state) = fake_link(Model { answers: false, ..Model::HEALTHY }, true);
        assert!(QuadRig::start(link).is_err());
        assert!(vibrations(&state).is_empty());
    }

    #[test]
    fn reads_sensors_and_counts_answers_while_polling() {
        let (link, state) = fake_link(Model::HEALTHY, false);
        let mut rig = QuadRig::start(link).unwrap();
        assert_eq!(rig.sensors(), None);
        rig.poll(Duration::from_millis(10)).unwrap();
        let sensors = rig.sensors().unwrap();
        assert_eq!(sensors.axes[0], ("LX", 0x80));
        assert_eq!(sensors.axes.len(), 6);
        // The controller only reports its key state to a host that pings.
        assert!(state.borrow().written.iter().any(|f| f[1] == 0x21));

        rig.apply(&[60, 0, 0, 0]).unwrap();
        rig.poll(Duration::from_millis(10)).unwrap();
        let facts = rig.facts();
        let commands = facts.iter().find(|(name, _)| name == "Vibration commands").unwrap();
        assert_eq!(commands.1, "2 sent, 2 answered by the controller, last flag 0x00");
        assert!(facts.iter().any(|(name, value)| name == "Battery" && value == "88 %, on battery"));
        assert!(facts.iter().any(|(name, _)| name == "Vibration mode"));
    }

    #[test]
    fn dropping_the_rig_switches_the_motors_off() {
        let (link, state) = fake_link(Model::HEALTHY, true);
        let mut rig = QuadRig::start(link).unwrap();
        rig.apply(&[0, 80, 0, 0, 0, 30]).unwrap();
        assert!(!state.borrow().motors.is_off());
        drop(rig);
        assert!(state.borrow().motors.is_off());
        assert_eq!(state.borrow().kernel, (0, 0));
    }

    #[test]
    fn a_failing_channel_is_reported() {
        let model = Model { writes_fail_after_motor_on: Some(1), ..Model::HEALTHY };
        let (link, _state) = fake_link(model, false);
        let mut rig = QuadRig::start(link).unwrap();
        rig.apply(&[50, 0, 0, 0]).unwrap();
        assert!(rig.apply(&[0, 50, 0, 0]).is_err());
    }
}
