//! Names the kinds of sound in a piece of audio.
//!
//! The model is CED-Tiny (Dinkel and others, "CED: Consistent ensemble distillation for audio
//! tagging", 2024): a small transformer that looks at a picture of the sound and gives every
//! one of 527 kinds of sound a score between 0 and 1. Its numbers are not part of this
//! program. They are read from the file its makers publish, [`Model::open`].
//!
//! Everything else is here, written out by hand with nothing but the standard library: the
//! picture ([`sound`]), the arithmetic ([`math`]) and the steps of the model below. One look
//! at a second of sound takes about two thousandths of a second on one core.

mod math;
mod sound;
mod weights;

use std::path::Path;

use math::Table;
use sound::{HOP, Picture, RANGES};
use weights::Weights;

/// Samples in a second of the sound the model takes.
pub const RATE: u32 = 16_000;
/// Kinds of sound it scores.
pub const KINDS: usize = 527;

/// Numbers in what the model knows of one patch of the picture.
const WIDTH: usize = 192;
/// Looks each layer takes at all patches together, and the numbers each look has.
const LOOKS: usize = 3;
const LOOK: usize = WIDTH / LOOKS;
const LAYERS: usize = 12;
const HIDDEN: usize = WIDTH * 4;
/// A patch is this many rows of the picture long and this many ranges high.
const PATCH: usize = 16;
const HIGH: usize = RANGES / PATCH;
/// The most patches in time: ten seconds.
const LONGEST: usize = 63;

/// The longest sound one look takes, in samples. Of more, the end is looked at.
pub const MOST: usize = (LONGEST * PATCH - 1) * HOP;
/// The shortest, one patch.
pub const LEAST: usize = (PATCH - 1) * HOP;

/// What every kind is to a controller, in the order of the model: `m` music, `v` a voice, `b`
/// a place or a quality of a recording, and `o` everything else, which is what can be felt.
/// After the tree the kinds are ordered in, where music and the human voice are branches.
const BRANCHES: &[u8; KINDS] = b"vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvoooooooooooooooooooooooooooooobooooooooooooooooooooomoooooooooooooooooooooooooooooooooooooooooooommmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooooobooooobbbbbbbbbbbbbbbbbbbbb";

/// What a look found: the highest score among the kinds that can be felt, among music and
/// among voices, and which kind that can be felt it was.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    pub effect: f32,
    pub music: f32,
    pub voice: f32,
    pub first: usize,
}

impl Found {
    /// From the score of every kind.
    pub fn of(scores: &[f32]) -> Found {
        let most = |branch: u8| {
            let of = scores.iter().zip(BRANCHES).enumerate().filter(|(_, (_, b))| **b == branch);
            of.map(|(kind, (score, _))| (*score, kind))
                .fold((0.0f32, 0), |most, x| if x.0 > most.0 { x } else { most })
        };
        let (effect, first) = most(b'o');
        Found { effect, music: most(b'm').0, voice: most(b'v').0, first }
    }
}

/// The names of the kinds, from the `config.json` that is published beside the model.
pub fn names(path: &Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    names_in(&text).ok_or_else(|| format!("{} does not name {KINDS} kinds", path.display()))
}

fn names_in(text: &str) -> Option<Vec<String>> {
    let list = &text[text.find("\"id2label\"")?..];
    let list = &list[list.find('{')? + 1..];
    let list = &list[..list.find('}')?];
    let mut names = vec![String::new(); KINDS];
    // Every entry is a number in quotes, a colon and a name in quotes.
    let mut parts = list.split('"');
    while let (Some(_), Some(number), Some(_), Some(name)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    {
        *names.get_mut(number.parse::<usize>().ok()?)? = name.to_string();
    }
    names.iter().all(|name| !name.is_empty()).then_some(names)
}

/// Every number of a row to the same scale.
struct Even {
    scale: Vec<f32>,
    shift: Vec<f32>,
    least: f32,
}

impl Even {
    fn read(weights: &Weights, name: &str, least: f32) -> Result<Even, String> {
        Ok(Even {
            scale: weights.table(&format!("{name}.weight"), &[WIDTH])?,
            shift: weights.table(&format!("{name}.bias"), &[WIDTH])?,
            least,
        })
    }

    fn apply(&self, from: &[f32], to: &mut [f32]) {
        math::even(from, to, &self.scale, &self.shift, self.least);
    }
}

struct Layer {
    before_looks: Even,
    looks: Table,
    after_looks: Table,
    before_hidden: Even,
    into_hidden: Table,
    out_of_hidden: Table,
}

fn table(weights: &Weights, name: &str, inputs: usize, outputs: usize) -> Result<Table, String> {
    let by_output = weights.table(&format!("{name}.weight"), &[outputs, inputs])?;
    Ok(Table::new(&by_output, inputs, outputs, weights.table(&format!("{name}.bias"), &[outputs])?))
}

pub struct Model {
    picture: Picture,
    /// Every range of the picture to the scale the model was taught with.
    range_scale: Vec<f32>,
    range_shift: Vec<f32>,
    patch: Table,
    /// What is added to a patch for where it is in time, and for how high it is.
    when: Vec<f32>,
    how_high: Vec<f32>,
    layers: Vec<Layer>,
    last: Even,
    before_kinds: Even,
    kinds: Table,
}

impl Model {
    /// The model from `model.safetensors` as its makers publish it.
    pub fn open(path: &Path) -> Result<Model, String> {
        let weights = Weights::open(path)?;
        Model::read(&weights)
            .map_err(|e| format!("{} is not a model this program knows: {e}", path.display()))
    }

    fn read(weights: &Weights) -> Result<Model, String> {
        let range = |name: &str| weights.table(&format!("encoder.init_bn.{name}"), &[RANGES]);
        let (mean, spread) = (range("running_mean")?, range("running_var")?);
        let range_scale: Vec<f32> =
            range("weight")?.iter().zip(&spread).map(|(w, s)| w / (s + 1e-5).sqrt()).collect();
        let range_shift =
            range("bias")?.iter().zip(&mean).zip(&range_scale).map(|((b, m), s)| b - m * s).collect();
        // The file has a patch as ranges by rows, which is how a patch is laid out here too.
        let patch = weights.table("encoder.patch_embed.proj.weight", &[WIDTH, 1, PATCH, PATCH])?;
        let patch_start = weights.table("encoder.patch_embed.proj.bias", &[WIDTH])?;
        // Both are a column for every number of a patch in the file, and a row for every place here.
        let turned = |by_number: Vec<f32>, places: usize| -> Vec<f32> {
            (0..places * WIDTH).map(|n| by_number[n % WIDTH * places + n / WIDTH]).collect()
        };
        let layers = (0..LAYERS)
            .map(|layer| {
                let name = format!("encoder.blocks.{layer}");
                Ok(Layer {
                    before_looks: Even::read(weights, &format!("{name}.norm1"), 1e-6)?,
                    looks: table(weights, &format!("{name}.attn.qkv"), WIDTH, 3 * WIDTH)?,
                    after_looks: table(weights, &format!("{name}.attn.proj"), WIDTH, WIDTH)?,
                    before_hidden: Even::read(weights, &format!("{name}.norm2"), 1e-6)?,
                    into_hidden: table(weights, &format!("{name}.mlp.fc1"), WIDTH, HIDDEN)?,
                    out_of_hidden: table(weights, &format!("{name}.mlp.fc2"), HIDDEN, WIDTH)?,
                })
            })
            .collect::<Result<Vec<Layer>, String>>()?;
        Ok(Model {
            picture: Picture::new(RATE),
            range_scale,
            range_shift,
            patch: Table::new(&patch, PATCH * PATCH, WIDTH, patch_start),
            when: turned(weights.table("encoder.time_pos_embed", &[1, WIDTH, 1, LONGEST])?, LONGEST),
            how_high: turned(weights.table("encoder.freq_pos_embed", &[1, WIDTH, HIGH, 1])?, HIGH),
            layers,
            last: Even::read(weights, "encoder.norm", 1e-6)?,
            before_kinds: Even::read(weights, "outputlayer.0", 1e-5)?,
            kinds: table(weights, "outputlayer.1", WIDTH, KINDS)?,
        })
    }

    /// The score of every kind, 0 to 1, for sound at [`RATE`] between -1 and 1. Nothing for
    /// less than [`LEAST`] samples; of more than [`MOST`] the end is taken.
    pub fn scores(&self, sound: &[f32]) -> Option<Vec<f32>> {
        let sound = &sound[sound.len().saturating_sub(MOST)..];
        let rows = self.picture.of(sound);
        let long = (rows.len() / RANGES / PATCH).min(LONGEST);
        if long == 0 {
            return None;
        }
        // Patches, one row of them after the other from the lowest ranges up.
        let count = HIGH * long;
        let mut patches = vec![0.0; count * PATCH * PATCH];
        for (n, patch) in patches.as_chunks_mut::<{ PATCH * PATCH }>().0.iter_mut().enumerate() {
            let (high, when) = (n / long, n % long);
            for (i, x) in patch.iter_mut().enumerate() {
                let range = high * PATCH + i / PATCH;
                *x = rows[(when * PATCH + i % PATCH) * RANGES + range] * self.range_scale[range]
                    + self.range_shift[range];
            }
        }
        let mut known = vec![0.0; count * WIDTH];
        self.patch.apply(&patches, count, &mut known);
        for (n, known) in known.as_chunks_mut::<WIDTH>().0.iter_mut().enumerate() {
            let (high, when) = (n / long, n % long);
            let places = self.when[when * WIDTH..].iter().zip(&self.how_high[high * WIDTH..]);
            known.iter_mut().zip(places).for_each(|(x, (when, high))| *x += when + high);
        }

        let mut even = vec![0.0; count * WIDTH];
        let mut looked = vec![0.0; count * 3 * WIDTH];
        let mut step = vec![0.0; count * WIDTH];
        let mut hidden = vec![0.0; count * HIDDEN];
        // One look: what each patch asks, what the others answer with turned on its side,
        // what they then give, and how much each patch takes from each. A row of patches is
        // filled up with nothing to a whole number of registers.
        let wide = count.next_multiple_of(16);
        let (mut asks, mut answers, mut gives) =
            (vec![0.0; count * LOOK], vec![0.0; LOOK * wide], vec![0.0; wide * LOOK]);
        let (mut takes, mut got, mut all) =
            (vec![0.0; count * wide], vec![0.0; count * LOOK], vec![0.0; count * WIDTH]);
        let near = 1.0 / (LOOK as f32).sqrt();
        for layer in &self.layers {
            layer.before_looks.apply(&known, &mut even);
            layer.looks.apply(&even, count, &mut looked);
            for look in 0..LOOKS {
                for (patch, looked) in looked.as_chunks::<{ 3 * WIDTH }>().0.iter().enumerate() {
                    for i in 0..LOOK {
                        asks[patch * LOOK + i] = looked[look * LOOK + i] * near;
                        answers[i * wide + patch] = looked[WIDTH + look * LOOK + i];
                        gives[patch * LOOK + i] = looked[2 * WIDTH + look * LOOK + i];
                    }
                }
                math::times(&asks, count, LOOK, &answers, wide, &mut takes);
                math::shares(&mut takes, wide, count);
                math::times(&takes, count, wide, &gives, LOOK, &mut got);
                for (all, got) in all.as_chunks_mut::<WIDTH>().0.iter_mut().zip(got.as_chunks::<LOOK>().0) {
                    all[look * LOOK..][..LOOK].copy_from_slice(got);
                }
            }
            layer.after_looks.apply(&all, count, &mut step);
            known.iter_mut().zip(&step).for_each(|(x, step)| *x += step);

            layer.before_hidden.apply(&known, &mut even);
            layer.into_hidden.apply(&even, count, &mut hidden);
            math::soften(&mut hidden);
            layer.out_of_hidden.apply(&hidden, count, &mut step);
            known.iter_mut().zip(&step).for_each(|(x, step)| *x += step);
        }
        self.last.apply(&known, &mut even);
        let mut mean = vec![0.0; WIDTH];
        for patch in even.as_chunks::<WIDTH>().0 {
            mean.iter_mut().zip(patch).for_each(|(mean, x)| *mean += x / count as f32);
        }
        let mut ready = vec![0.0; WIDTH];
        self.before_kinds.apply(&mean, &mut ready);
        let mut scores = vec![0.0; KINDS];
        self.kinds.apply(&ready, 1, &mut scores);
        scores.iter_mut().for_each(|x| *x = 1.0 / (1.0 + (-*x).exp()));
        Some(scores)
    }

    /// [`Model::scores`], summed up.
    pub fn find(&self, sound: &[f32]) -> Option<Found> {
        self.scores(sound).map(|scores| Found::of(&scores))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_found_is_the_highest_of_each_branch() {
        assert_eq!(BRANCHES.iter().filter(|b| !b"mvbo".contains(b)).count(), 0);
        let mut scores = vec![0.01; KINDS];
        let kind = |branch: u8, nth: usize| (0..KINDS).filter(|k| BRANCHES[*k] == branch).nth(nth).unwrap();
        (scores[kind(b'o', 40)], scores[kind(b'o', 7)]) = (0.6, 0.3);
        (scores[kind(b'm', 3)], scores[kind(b'v', 0)], scores[kind(b'b', 2)]) = (0.8, 0.2, 0.9);
        let found = Found::of(&scores);
        assert_eq!(found, Found { effect: 0.6, music: 0.8, voice: 0.2, first: kind(b'o', 40) });
        // The first kind is speech and the last ones are places, as in the model.
        assert_eq!((BRANCHES[0], BRANCHES[KINDS - 1]), (b'v', b'b'));
    }

    #[test]
    fn names_are_read_in_the_order_of_their_numbers() {
        let entries: Vec<String> = (0..KINDS).rev().map(|k| format!("\"{k}\": \"Kind, {k}\"")).collect();
        let text = format!(
            "{{\"depth\": 12, \"id2label\": {{\n {} \n}}, \"label2id\": {{}}}}",
            entries.join(",\n ")
        );
        let names = names_in(&text).unwrap();
        assert_eq!((names[0].as_str(), names[526].as_str()), ("Kind, 0", "Kind, 526"));
        // One too few, and it is not the list of this model.
        assert!(names_in(&text.replace("\"526\": \"Kind, 526\",", "")).is_none());
        assert!(names_in("{}").is_none());
    }

    /// With the numbers of the model, which are not part of this program: set
    /// `SOUND_KINDS_MODEL` to its file. Silence holds no effect, no music and no voice, and a
    /// sound is scored whatever its length.
    #[test]
    #[ignore = "needs the file of the model"]
    fn the_model_finds_nothing_in_silence() {
        let model = Model::open(Path::new(&std::env::var("SOUND_KINDS_MODEL").unwrap())).unwrap();
        assert!(model.scores(&[0.0; 100]).is_none());
        let quiet = model.find(&vec![0.0; 2 * RATE as usize]).unwrap();
        assert!(quiet.effect < 0.15 && quiet.music < 0.15 && quiet.voice < 0.15, "{quiet:?}");
        let mut state = 1u32;
        let noise: Vec<f32> = (0..12 * RATE)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / (1 << 23) as f32 - 1.0
            })
            .collect();
        for length in [LEAST, RATE as usize / 2, RATE as usize, MOST, noise.len()] {
            let scores = model.scores(&noise[..length]).unwrap();
            assert!(
                scores.len() == KINDS && scores.iter().all(|score| (0.0..=1.0).contains(score)),
                "{length} samples"
            );
            assert_ne!(Found::of(&scores), quiet);
        }
        // Of more than it takes, the end is what counts.
        assert_eq!(model.scores(&noise), model.scores(&noise[noise.len() - MOST..]));
    }
}
