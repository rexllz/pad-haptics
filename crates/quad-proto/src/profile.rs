//! The parts of a stored profile that describe vibration, triggers and lights.
//!
//! The profile is a packed little-endian record of [`PROFILE_LEN`] bytes. Only fields needed to
//! understand what the actuators are set to do are decoded here; nothing in this module can
//! write a profile.

/// Length of a profile in bytes (thirteen blocks of 48).
pub const PROFILE_LEN: usize = 624;

/// A valid profile starts with this marker.
pub const VALID_MARK: u32 = 0xC3A5_963C;

/// Byte offsets inside a profile.
mod at {
    pub const MARK: usize = 0;
    pub const LIGHT_KIND: usize = 4;
    pub const LIGHT_BGR: usize = 5;
    pub const FLAGS: usize = 8;
    pub const LEVELS: usize = 9;
    pub const TRIGGER_THRESHOLD: usize = 13;
    pub const TRIGGER_FLAGS: usize = 15;
    pub const TRIGGER_EFFECT: usize = 263;
    pub const TRIGGER_EFFECT_LEN: usize = 53;
}

/// How the controller turns a vibration request into motor activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VibrationMode {
    /// Grips and triggers all follow the request.
    AllTogether,
    /// Left grip and left trigger only.
    LeftSide,
    /// Right grip and right trigger only.
    RightSide,
    /// Strength follows how far a trigger is pulled, ignoring the game.
    FollowTriggerTravel,
    /// Vibrates when a trigger passes a set point, ignoring the game.
    AtTriggerPoint,
    /// What the game sends over the standard protocol, unchanged.
    GameProtocol,
    Unknown(u8),
}

impl VibrationMode {
    pub fn from_raw(raw: u8) -> VibrationMode {
        match raw {
            0 => VibrationMode::AllTogether,
            1 => VibrationMode::LeftSide,
            2 => VibrationMode::RightSide,
            3 => VibrationMode::FollowTriggerTravel,
            4 => VibrationMode::AtTriggerPoint,
            5 => VibrationMode::GameProtocol,
            n => VibrationMode::Unknown(n),
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            VibrationMode::AllTogether => "grips and triggers follow the game together",
            VibrationMode::LeftSide => "left grip and left trigger only",
            VibrationMode::RightSide => "right grip and right trigger only",
            VibrationMode::FollowTriggerTravel => "strength follows trigger travel, game ignored",
            VibrationMode::AtTriggerPoint => "vibrates at a set trigger point, game ignored",
            VibrationMode::GameProtocol => "game protocol passed through unchanged",
            VibrationMode::Unknown(_) => "unknown mode",
        }
    }
}

/// Vibration settings. Levels run from 0 to 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vibration {
    pub mode: VibrationMode,
    pub left_grip_level: u8,
    pub right_grip_level: u8,
    pub left_trigger_level: u8,
    pub right_trigger_level: u8,
    /// Trigger positions (0 to 255) used by [`VibrationMode::AtTriggerPoint`].
    pub left_trigger_point: u8,
    pub right_trigger_point: u8,
    /// Lights flash while the motors run.
    pub lights_flash: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lights {
    /// 0 breathing, 1 steady, 2 flowing.
    pub kind: u8,
    pub rgb: [u8; 3],
    pub frequency_level: u8,
    pub brightness_level: u8,
    pub logo_off: bool,
    pub grips_off: bool,
}

/// What an adaptive trigger does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerEffectKind {
    /// Resistance from a start point on.
    Damping,
    /// Vibration from a start point on.
    Vibration,
    /// Resistance that gives way, like a gun trigger.
    Break,
    Unknown(u8),
}

impl TriggerEffectKind {
    pub fn from_raw(raw: u8) -> TriggerEffectKind {
        match raw {
            0 => TriggerEffectKind::Damping,
            1 => TriggerEffectKind::Vibration,
            2 => TriggerEffectKind::Break,
            n => TriggerEffectKind::Unknown(n),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Damping {
    pub start: u8,
    pub strength: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TriggerVibration {
    pub start: u8,
    pub strength: u8,
    pub start_strength: u8,
    pub frequency: u8,
    pub report_position: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Break {
    pub start: u8,
    pub strength: u8,
    pub range: u8,
    pub report_position: u8,
}

/// Names of the presets, in the order the profile stores their parameters.
pub const DAMPING_PRESETS: [&str; 4] = ["heavy truck", "kart", "sports car", "trigger lock"];
pub const VIBRATION_PRESETS: [&str; 5] = ["bow", "greatsword", "machine gun", "charge gun", "vibration"];
pub const BREAK_PRESETS: [&str; 4] = ["fist", "club", "pistol", "sniper"];

/// The adaptive-trigger settings of one trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerEffect {
    /// Which entry of the vendor's menu is selected; 0 is "regular", no effect.
    pub menu_entry: u8,
    pub kind: TriggerEffectKind,
    /// Which preset of that kind is active.
    pub preset: u8,
    pub damping: [Damping; 4],
    pub vibration: [TriggerVibration; 5],
    pub breaks: [Break; 4],
}

/// Read-only view of a profile.
#[derive(Debug, Clone, Copy)]
pub struct Profile<'a>(pub &'a [u8]);

impl<'a> Profile<'a> {
    fn byte(&self, i: usize) -> Option<u8> {
        self.0.get(i).copied()
    }

    /// Whether the record starts with the marker of a valid profile.
    pub fn is_valid(&self) -> bool {
        self.0.get(at::MARK..at::MARK + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            == Some(VALID_MARK)
    }

    pub fn vibration(&self) -> Option<Vibration> {
        let flags = self.byte(at::FLAGS)?;
        let l = self.0.get(at::LEVELS..at::LEVELS + 3)?;
        Some(Vibration {
            mode: VibrationMode::from_raw(l[2] >> 4),
            left_trigger_level: l[0] >> 4,
            left_grip_level: l[1] & 0xF,
            right_trigger_level: l[1] >> 4,
            right_grip_level: l[2] & 0xF,
            left_trigger_point: self.byte(at::TRIGGER_THRESHOLD)?,
            right_trigger_point: self.byte(at::TRIGGER_THRESHOLD + 1)?,
            lights_flash: flags & 1 == 1,
        })
    }

    pub fn lights(&self) -> Option<Lights> {
        let bgr = self.0.get(at::LIGHT_BGR..at::LIGHT_BGR + 3)?;
        let flags = self.byte(at::FLAGS)?;
        Some(Lights {
            kind: self.byte(at::LIGHT_KIND)?,
            rgb: [bgr[2], bgr[1], bgr[0]],
            frequency_level: (flags >> 1) & 0xF,
            brightness_level: self.byte(at::LEVELS)? & 0xF,
            logo_off: flags >> 6 & 1 == 1,
            grips_off: flags >> 7 & 1 == 1,
        })
    }

    /// Hair-trigger switches: (left, right).
    pub fn quick_triggers(&self) -> Option<(bool, bool)> {
        let b = self.byte(at::TRIGGER_FLAGS)?;
        Some((b & 1 == 1, b >> 1 & 1 == 1))
    }

    /// Adaptive-trigger settings; `side` 0 is the left trigger, 1 the right.
    pub fn trigger_effect(&self, side: usize) -> Option<TriggerEffect> {
        if side > 1 {
            return None;
        }
        let base = at::TRIGGER_EFFECT + side * at::TRIGGER_EFFECT_LEN;
        let b = self.0.get(base..base + at::TRIGGER_EFFECT_LEN)?;
        let mut damping = [Damping::default(); 4];
        for (i, d) in damping.iter_mut().enumerate() {
            let p = &b[4 + 2 * i..];
            *d = Damping { start: p[0], strength: p[1] };
        }
        let mut vibration = [TriggerVibration::default(); 5];
        for (i, v) in vibration.iter_mut().enumerate() {
            let p = &b[12 + 5 * i..];
            *v = TriggerVibration {
                start: p[0],
                strength: p[1],
                start_strength: p[2],
                frequency: p[3],
                report_position: p[4],
            };
        }
        let mut breaks = [Break::default(); 4];
        for (i, s) in breaks.iter_mut().enumerate() {
            let p = &b[37 + 4 * i..];
            *s = Break { start: p[0], strength: p[1], range: p[2], report_position: p[3] };
        }
        Some(TriggerEffect {
            menu_entry: b[0],
            kind: TriggerEffectKind::from_raw(b[1]),
            preset: b[2],
            damping,
            vibration,
            breaks,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut p = vec![0u8; PROFILE_LEN];
        p[0..4].copy_from_slice(&VALID_MARK.to_le_bytes());
        p[4] = 1; // steady light
        p[5..8].copy_from_slice(&[0x33, 0x22, 0x11]); // blue, green, red
        p[8] = 0b1000_0101; // flash on vibration, frequency 2, grip lights off
        p[9] = 0x23; // brightness 3, left trigger level 2
        p[10] = 0x14; // left grip 4, right trigger 1
        p[11] = 0x52; // right grip 2, mode 5
        p[13] = 110;
        p[14] = 200;
        p[15] = 0b10; // right hair trigger
        let lt = 263;
        p[lt..lt + 3].copy_from_slice(&[2, 0, 1]);
        p[lt + 4..lt + 8].copy_from_slice(&[10, 20, 30, 40]); // damping presets 0 and 1
        let rt = 263 + 53;
        p[rt..rt + 3].copy_from_slice(&[7, 2, 3]);
        p[rt + 12..rt + 17].copy_from_slice(&[1, 2, 3, 4, 5]); // vibration preset 0
        p[rt + 37 + 12..rt + 37 + 16].copy_from_slice(&[9, 8, 7, 6]); // break preset 3
        p
    }

    #[test]
    fn decodes_vibration_settings() {
        let raw = sample();
        let p = Profile(&raw);
        assert!(p.is_valid());
        let v = p.vibration().unwrap();
        assert_eq!(v.mode, VibrationMode::GameProtocol);
        assert_eq!((v.left_grip_level, v.right_grip_level), (4, 2));
        assert_eq!((v.left_trigger_level, v.right_trigger_level), (2, 1));
        assert_eq!((v.left_trigger_point, v.right_trigger_point), (110, 200));
        assert!(v.lights_flash);
        assert_eq!(p.quick_triggers(), Some((false, true)));
    }

    #[test]
    fn decodes_lights() {
        let raw = sample();
        let l = Profile(&raw).lights().unwrap();
        assert_eq!(l.kind, 1);
        assert_eq!(l.rgb, [0x11, 0x22, 0x33]);
        assert_eq!((l.frequency_level, l.brightness_level), (2, 3));
        assert!(!l.logo_off);
        assert!(l.grips_off);
    }

    #[test]
    fn decodes_trigger_effects() {
        let raw = sample();
        let p = Profile(&raw);
        let lt = p.trigger_effect(0).unwrap();
        assert_eq!((lt.menu_entry, lt.kind, lt.preset), (2, TriggerEffectKind::Damping, 1));
        assert_eq!(lt.damping[0], Damping { start: 10, strength: 20 });
        assert_eq!(lt.damping[1], Damping { start: 30, strength: 40 });
        let rt = p.trigger_effect(1).unwrap();
        assert_eq!((rt.menu_entry, rt.kind, rt.preset), (7, TriggerEffectKind::Break, 3));
        assert_eq!(
            rt.vibration[0],
            TriggerVibration { start: 1, strength: 2, start_strength: 3, frequency: 4, report_position: 5 }
        );
        assert_eq!(rt.breaks[3], Break { start: 9, strength: 8, range: 7, report_position: 6 });
        assert!(p.trigger_effect(2).is_none());
    }

    #[test]
    fn short_or_blank_records_are_not_trusted() {
        assert!(!Profile(&[0u8; PROFILE_LEN]).is_valid());
        let p = Profile(&[0u8; 8]);
        assert!(!p.is_valid());
        assert!(p.vibration().is_none());
        assert!(p.trigger_effect(0).is_none());
        assert_eq!(VibrationMode::from_raw(9), VibrationMode::Unknown(9));
    }

    #[test]
    fn trigger_blocks_end_where_the_next_field_starts() {
        // The two trigger blocks are followed by the advanced light settings at byte 369.
        assert_eq!(at::TRIGGER_EFFECT + 2 * at::TRIGGER_EFFECT_LEN, 369);
        assert_eq!(PROFILE_LEN % crate::BLOCK_LEN, 0);
    }
}
