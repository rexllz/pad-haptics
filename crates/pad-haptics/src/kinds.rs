//! What kind of sound plays: a model that names it, and the sounds it named before.
//!
//! The model is slow to know. It wants a second or two of a sound, so it runs beside the
//! loop that drives the motors, about once a second, on the last two seconds. What it says
//! of a sound is kept with the sound's [`Shape`]. The next time that shape is heard the
//! answer is there within half a second, and the model is asked less often.
//!
//! Without the model nothing is named and nothing is remembered, and a sound that goes on
//! counts by its grain alone.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender};

use haptic_signal::{Remembered, Shape};
use sound_kinds::{Found, Model};

/// Where the model is, under the folder for the data of programs, and its two files.
const FOLDER: &str = "pad-haptics/kinds";
const MODEL: &str = "model.safetensors";
const NAMES: &str = "config.json";
/// The sounds that were named, under the folder for the state of programs.
const NAMED: &str = "pad-haptics/sounds-named";

/// There is an effect in a sound when a kind of effect scores this high, whatever else
/// plays. To go by the highest score of all would hide an effect under music of the same
/// loudness three times of four.
const EFFECT_FROM: f32 = 0.15;
/// Seconds of sound the model is given. With less it misses more, with more it answers late.
const LOOK_SECONDS: usize = 2;
/// Ticks of the loop from one question to the next: a second.
const ASK_EVERY: u32 = 20;
/// Of that many questions about a sound that is known, one is still asked, so that what is
/// remembered can be put right.
const KNOWN_EVERY: u32 = 4;
/// Ticks for which an answer holds. It is about the sound up to the question.
const HOLDS: u32 = 50;
/// Ticks after which what was learned is written down: five minutes.
const SAVE_EVERY: u32 = 6_000;
/// Samples the filter of [`Down`] takes on each side.
const SIDE: isize = 24;

/// Sound at the rate it is heard at to the rate of the model: what lies above the new half
/// rate is taken out, then one sample of every few is kept.
struct Down {
    taps: Vec<f32>,
    last: Vec<f32>,
    at: usize,
    every: usize,
    since: usize,
}

impl Down {
    fn new(from: u32, to: u32) -> Down {
        let every = (from / to).max(1) as usize;
        let cut = 0.45 / every as f64;
        let tap = |n: isize| {
            let x = n as f64;
            let pass = if n == 0 {
                2.0 * cut
            } else {
                (std::f64::consts::TAU * cut * x).sin() / (std::f64::consts::PI * x)
            };
            (pass * (0.5 + 0.5 * (std::f64::consts::PI * x / (SIDE + 1) as f64).cos())) as f32
        };
        let taps: Vec<f32> = (-SIDE..=SIDE).map(tap).collect();
        Down { last: vec![0.0; taps.len()], taps, at: 0, every, since: 0 }
    }

    fn push(&mut self, sample: f32) -> Option<f32> {
        self.last[self.at] = if sample.is_finite() { sample } else { 0.0 };
        self.at = (self.at + 1) % self.last.len();
        self.since += 1;
        if self.since < self.every {
            return None;
        }
        self.since = 0;
        let (late, early) = self.last.split_at(self.at);
        Some(early.iter().chain(late).zip(&self.taps).map(|(x, tap)| x * tap).sum())
    }
}

/// Something that names what is in a piece of sound at the rate of the model.
pub type Look = Box<dyn FnMut(&[f32]) -> Option<Found> + Send>;

pub struct Kinds {
    /// The way to the model and back. Without a model there is neither.
    asks: Option<SyncSender<Vec<f32>>>,
    answers: Option<Receiver<Option<Found>>>,
    names: Vec<String>,
    down: Down,
    sound: VecDeque<f32>,
    remembered: Remembered,
    file: Option<PathBuf>,
    unsaved: bool,
    tick: u32,
    /// A question is on its way. With it the shape of the sound, if the sound had that
    /// shape for all the time the model is given: its answer is about all of that time, and
    /// must not be remembered for a sound that had only just begun.
    asked: Option<Option<Shape>>,
    /// The shape at each of the last two questions.
    earlier: [Option<Shape>; 2],
    questions: u32,
    /// What the model said last, and at which tick.
    said: Option<(bool, u32)>,
    now: Option<bool>,
    known: bool,
    news: Option<String>,
}

fn under(variable: &str, default: &str) -> Option<PathBuf> {
    match std::env::var_os(variable) {
        Some(folder) if !folder.is_empty() => Some(PathBuf::from(folder)),
        _ => Some(PathBuf::from(std::env::var_os("HOME")?).join(default)),
    }
}

impl Kinds {
    /// With the model that is installed, if one is, and with what was remembered, if `keep`.
    /// The second part is what to tell whoever started the program.
    pub fn open(rate: u32, keep: bool) -> (Kinds, String) {
        let folder = under("XDG_DATA_HOME", ".local/share").map(|data| data.join(FOLDER));
        let file = under("XDG_STATE_HOME", ".local/state").map(|state| state.join(NAMED)).filter(|_| keep);
        let model = folder.as_ref().map(|folder| folder.join(MODEL)).filter(|file| file.exists());
        let (look, names, told): (Option<Look>, Vec<String>, String) = match model.as_deref().map(Model::open)
        {
            Some(Ok(model)) => {
                let names = folder.as_ref().and_then(|folder| sound_kinds::names(&folder.join(NAMES)).ok());
                (Some(Box::new(move |sound| model.find(sound))), names.unwrap_or_default(), String::new())
            }
            Some(Err(why)) => (None, Vec::new(), format!("{why}. ")),
            None => (None, Vec::new(), String::new()),
        };
        let remembered = match (&look, &file) {
            (Some(_), Some(file)) => {
                Remembered::from_text(&std::fs::read_to_string(file).unwrap_or_default())
            }
            _ => Remembered::default(),
        };
        let told = match (&look, &file) {
            (Some(_), Some(file)) => format!(
                "kinds of sound: named by the model. Sounds known from before: {}. What it names is remembered in {}",
                remembered.len(),
                file.display()
            ),
            (Some(_), None) => "kinds of sound: named by the model".to_string(),
            (None, _) => format!(
                "kinds of sound: {told}no model is installed (./install.sh --model), so of the sounds that go on only plain noise is felt"
            ),
        };
        (Kinds::with(rate, look, names, remembered, file), told)
    }

    /// With this in the place of the model.
    pub fn with(
        rate: u32,
        look: Option<Look>,
        names: Vec<String>,
        remembered: Remembered,
        file: Option<PathBuf>,
    ) -> Kinds {
        let (asks, answers) = match look {
            Some(mut look) => {
                let (asks, questions) = mpsc::sync_channel::<Vec<f32>>(1);
                let (tell, answers) = mpsc::sync_channel(1);
                let work = move || {
                    for sound in questions {
                        if tell.send(look(&sound)).is_err() {
                            break;
                        }
                    }
                };
                // Without a thread there are no answers, which is what no model is.
                match std::thread::Builder::new().name("kinds".into()).spawn(work) {
                    Ok(_) => (Some(asks), Some(answers)),
                    Err(_) => (None, None),
                }
            }
            None => (None, None),
        };
        Kinds {
            asks,
            answers,
            names,
            down: Down::new(rate, sound_kinds::RATE),
            sound: VecDeque::new(),
            remembered,
            file,
            unsaved: false,
            tick: 0,
            asked: None,
            earlier: [None; 2],
            questions: 0,
            said: None,
            now: None,
            known: false,
            news: None,
        }
    }

    /// One sample of what is heard, both sides together.
    pub fn push(&mut self, sample: f32) {
        if self.asks.is_some()
            && let Some(sample) = self.down.push(sample)
        {
            if self.sound.len() >= LOOK_SECONDS * sound_kinds::RATE as usize {
                self.sound.pop_front();
            }
            self.sound.push_back(sample);
        }
    }

    /// One tick of the loop, with the shape of the sound now. Whether there is an effect in
    /// the sound, or nothing when that is not known.
    pub fn tick(&mut self, shape: Option<Shape>) -> Option<bool> {
        self.tick += 1;
        while let Some(found) = self.answers.as_ref().and_then(|answers| answers.try_recv().ok()) {
            let about = self.asked.take().flatten();
            let Some(found) = found else { continue };
            let effect = found.effect >= EFFECT_FROM;
            self.said = Some((effect, self.tick));
            if let Some(shape) = about {
                self.remembered.learn(shape, effect);
                self.unsaved = true;
            }
            let name = self.names.get(found.first).map_or(format!("kind {}", found.first), Clone::clone);
            self.news = Some(format!(
                "{}: {name} {:.2}, music {:.2}, voice {:.2}",
                if effect { "an effect" } else { "no effect" },
                found.effect,
                found.music,
                found.voice
            ));
        }
        let recalled = shape.as_ref().and_then(|shape| self.remembered.recall(shape));
        if self.tick.is_multiple_of(ASK_EVERY) {
            if let (Some(asks), Some(now)) = (&self.asks, shape)
                && self.asked.is_none()
                && self.sound.len() >= sound_kinds::LEAST
            {
                self.questions += 1;
                if (recalled.is_none() || self.questions.is_multiple_of(KNOWN_EVERY))
                    && asks.try_send(self.sound.iter().copied().collect()).is_ok()
                {
                    let steady =
                        self.earlier.iter().all(|earlier| earlier.is_some_and(|earlier| earlier.same(&now)));
                    self.asked = Some(shape.filter(|_| steady));
                }
            }
            self.earlier = [shape, self.earlier[0]];
        }
        if self.tick.is_multiple_of(SAVE_EVERY) {
            let _ = self.save();
        }
        let model = self.said.filter(|(_, at)| self.tick - at <= HOLDS).map(|(effect, _)| effect);
        self.known = recalled.is_some();
        self.now = recalled.or(model);
        self.now
    }

    /// What is believed of the sound now, and whether that is remembered.
    pub fn now(&self) -> (Option<bool>, bool) {
        (self.now, self.known)
    }

    /// What the model said since the last call, in words.
    pub fn news(&mut self) -> Option<String> {
        self.news.take()
    }

    /// Write down what was learned, if anything was and it is to be kept.
    pub fn save(&mut self) -> Result<(), String> {
        let Some(file) = self.file.as_ref().filter(|_| self.unsaved) else { return Ok(()) };
        let wrong = |e: std::io::Error| format!("cannot write {}: {e}", file.display());
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).map_err(wrong)?;
        }
        // Whole or not at all: a file that is cut off would lose what was known.
        let new = file.with_extension("new");
        std::fs::write(&new, self.remembered.to_text()).map_err(wrong)?;
        std::fs::rename(&new, file).map_err(wrong)?;
        self.unsaved = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn shape(n: i8) -> Shape {
        Shape([n, -n, n, -n, 0, 0, 0, 0, n, n, -n, -n])
    }

    /// A model that finds an effect in loud sound and none in soft sound.
    fn by_loudness() -> Look {
        Box::new(|sound| {
            let level = (sound.iter().map(|x| x * x).sum::<f32>() / sound.len() as f32).sqrt();
            Some(Found { effect: if level > 0.1 { 0.8 } else { 0.05 }, music: 0.3, voice: 0.0, first: 2 })
        })
    }

    /// Run for `ticks` with a steady sound of this level and shape, and say what was believed
    /// at the end.
    fn run(kinds: &mut Kinds, level: f32, shape: Option<Shape>, ticks: u32) -> Option<bool> {
        let mut said = None;
        for _ in 0..ticks {
            for n in 0..RATE / 20 {
                kinds.push(
                    level
                        * std::f32::consts::SQRT_2
                        * (std::f32::consts::TAU * 1000.0 * n as f32 / RATE as f32).sin(),
                );
            }
            said = kinds.tick(shape);
            // The model answers in its own time.
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        said
    }

    #[test]
    fn sound_comes_down_to_the_rate_of_the_model_without_what_lies_above_it() {
        let level = |hz: f32| {
            let mut down = Down::new(RATE, sound_kinds::RATE);
            let out: Vec<f32> = (0..RATE)
                .filter_map(|n| down.push((std::f32::consts::TAU * hz * n as f32 / RATE as f32).sin()))
                .collect();
            assert_eq!(out.len(), sound_kinds::RATE as usize);
            (out[1000..].iter().map(|x| x * x).sum::<f32>() / (out.len() - 1000) as f32).sqrt()
                * std::f32::consts::SQRT_2
        };
        // What the model can hear passes as it is, what would turn into another pitch does not.
        assert!((level(1_000.0) - 1.0).abs() < 0.01 && (level(5_000.0) - 1.0).abs() < 0.05);
        assert!(level(10_000.0) < 0.02 && level(15_000.0) < 0.01, "{} {}", level(10_000.0), level(15_000.0));
    }

    #[test]
    fn the_model_is_asked_about_a_sound_and_believed_for_a_while() {
        let mut kinds = Kinds::with(
            RATE,
            Some(by_loudness()),
            vec!["Speech".into(), "Shout".into(), "Fire".into()],
            Remembered::default(),
            None,
        );
        // Nothing is known before it answered, and it is not asked about silence.
        assert_eq!(run(&mut kinds, 0.5, None, 40), None);
        assert_eq!(kinds.news(), None);
        assert_eq!(run(&mut kinds, 0.5, Some(shape(20)), 30), Some(true));
        assert_eq!(kinds.news().as_deref(), Some("an effect: Fire 0.80, music 0.30, voice 0.00"));
        // A soft sound of another shape: no effect, once the two seconds are full of it.
        assert_eq!(run(&mut kinds, 0.01, Some(shape(-20)), 70), Some(false));
        // It is the model that says so: the sound has not been heard often enough to be known.
        assert_eq!(kinds.now(), (Some(false), false));
        // When the sound is over, what was said of it holds a little and then no more.
        assert_eq!(run(&mut kinds, 0.0, None, 20), Some(false));
        assert_eq!(run(&mut kinds, 0.0, None, HOLDS), None);
    }

    #[test]
    fn a_sound_that_was_named_is_known_at_once_the_next_time() {
        let mut kinds = Kinds::with(RATE, Some(by_loudness()), Vec::new(), Remembered::default(), None);
        run(&mut kinds, 0.5, Some(shape(20)), 110);
        assert_eq!(kinds.now(), (Some(true), true));
        // Another sound, then silence until nothing is believed.
        run(&mut kinds, 0.01, Some(shape(-20)), 80);
        assert_eq!(run(&mut kinds, 0.0, None, 2 * HOLDS), None);
        // The first sound again: known on the first tick, before the model could have heard it.
        assert_eq!(run(&mut kinds, 0.5, Some(shape(21)), 1), Some(true));
        assert_eq!(kinds.now(), (Some(true), true));
        // And about a known sound the model is asked only now and then.
        kinds.news();
        let mut answers = 0;
        for _ in 0..8 * ASK_EVERY {
            run(&mut kinds, 0.5, Some(shape(20)), 1);
            answers += u32::from(kinds.news().is_some());
        }
        assert!((1..=3).contains(&answers), "{answers} answers in 8 seconds");
    }

    #[test]
    fn what_is_said_while_a_sound_changes_is_not_remembered_for_the_new_sound() {
        let mut kinds = Kinds::with(RATE, Some(by_loudness()), Vec::new(), Remembered::default(), None);
        // A loud sound, then a soft one of another shape, each too short to fill what the
        // model is given twice over: the model still finds the loud one in what it hears.
        for _ in 0..6 {
            run(&mut kinds, 0.5, Some(shape(20)), 30);
            run(&mut kinds, 0.01, Some(shape(-20)), 30);
        }
        run(&mut kinds, 0.0, None, 2 * HOLDS);
        // Neither is known as what the other is.
        assert_ne!(run(&mut kinds, 0.01, Some(shape(-20)), 1), Some(true));
        assert_ne!(run(&mut kinds, 0.5, Some(shape(20)), 1), Some(false));
    }

    #[test]
    fn without_a_model_nothing_is_named_and_nothing_is_kept() {
        let folder = std::env::temp_dir().join(format!("pad-haptics-kinds-{}", std::process::id()));
        let file = folder.join("named");
        let mut kinds = Kinds::with(RATE, None, Vec::new(), Remembered::default(), Some(file.clone()));
        assert_eq!(run(&mut kinds, 0.5, Some(shape(20)), 60), None);
        assert_eq!(kinds.now(), (None, false));
        kinds.save().unwrap();
        assert!(!file.exists());
        // With one, what was learned is written when asked, and read the next time.
        let mut kinds =
            Kinds::with(RATE, Some(by_loudness()), Vec::new(), Remembered::default(), Some(file.clone()));
        run(&mut kinds, 0.5, Some(shape(20)), 110);
        kinds.save().unwrap();
        let again = Remembered::from_text(&std::fs::read_to_string(&file).unwrap());
        assert_eq!(again.recall(&shape(20)), Some(true));
        let mut kinds = Kinds::with(RATE, Some(by_loudness()), Vec::new(), again, Some(file));
        assert_eq!(run(&mut kinds, 0.5, Some(shape(20)), 1), Some(true));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
