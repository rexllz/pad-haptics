//! The numbers of a model, read from a safetensors file.
//!
//! The file is a length, a description in JSON and then every table as plain little-endian
//! numbers. It holds no program, and nothing in it is trusted: a table is only given out when
//! it has the shape the model here expects and lies wholly inside the file.

use std::path::Path;

/// The largest description that is read. The one of the model here has 12 KB.
const LONGEST_HEADER: u64 = 1 << 20;

pub struct Weights {
    header: String,
    data: Vec<u8>,
}

impl Weights {
    pub fn open(path: &Path) -> Result<Weights, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Weights::from_bytes(bytes)
            .map_err(|e| format!("{} is not a model this program knows: {e}", path.display()))
    }

    pub fn from_bytes(mut bytes: Vec<u8>) -> Result<Weights, String> {
        let length: [u8; 8] = bytes.get(..8).and_then(|b| b.try_into().ok()).ok_or("it is too short")?;
        let length = u64::from_le_bytes(length);
        if length > LONGEST_HEADER || length as usize > bytes.len() - 8 {
            return Err("its description is longer than the file".into());
        }
        let data = bytes.split_off(8 + length as usize);
        let header = String::from_utf8(bytes.split_off(8)).map_err(|_| "its description is not text")?;
        // Names and numbers hold no spaces, so none are needed to find them.
        Ok(Weights { header: header.split_ascii_whitespace().collect(), data })
    }

    /// The table called `name`, which has to hold 32-bit numbers in exactly this shape.
    pub fn table(&self, name: &str, shape: &[usize]) -> Result<Vec<f32>, String> {
        let wrong = |what: &str| format!("{name} {what}");
        let key = format!("\"{name}\":{{");
        let from = self.header.find(&key).ok_or_else(|| wrong("is missing"))? + key.len();
        let entry = &self.header[from..];
        let entry = &entry[..entry.find('}').ok_or_else(|| wrong("is cut off"))?];
        let list = |field: &str| -> Option<Vec<usize>> {
            let key = format!("\"{field}\":[");
            let rest = &entry[entry.find(&key)? + key.len()..];
            let rest = &rest[..rest.find(']')?];
            if rest.is_empty() {
                return Some(Vec::new());
            }
            rest.split(',').map(|n| n.parse().ok()).collect()
        };
        if !entry.contains("\"dtype\":\"F32\"") {
            return Err(wrong("does not hold 32-bit numbers"));
        }
        if list("shape").as_deref() != Some(shape) {
            return Err(wrong("has another shape"));
        }
        let count: usize = shape.iter().product();
        let place =
            list("data_offsets").filter(|place| place.len() == 2).ok_or_else(|| wrong("has no place"))?;
        let bytes = place[1]
            .checked_sub(place[0])
            .filter(|length| *length == count * 4)
            .and_then(|_| self.data.get(place[0]..place[1]))
            .ok_or_else(|| wrong("lies outside the file"))?;
        Ok(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A file with these tables, each filled with its own number.
    pub(crate) fn file(tables: &[(&str, &[usize], f32)]) -> Vec<u8> {
        let (mut header, mut data) = (String::from("{"), Vec::new());
        for (name, shape, value) in tables {
            let count: usize = shape.iter().product();
            let shape: Vec<String> = shape.iter().map(usize::to_string).collect();
            header += &format!(
                "\"{name}\": {{\"dtype\":\"F32\", \"shape\":[{}], \"data_offsets\":[{}, {}]}},",
                shape.join(", "),
                data.len(),
                data.len() + count * 4
            );
            data.extend(std::iter::repeat_n(value.to_le_bytes(), count).flatten());
        }
        header += "\"__metadata__\":{\"format\":\"pt\"}}";
        let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
        bytes.extend(header.bytes());
        bytes.extend(data);
        bytes
    }

    #[test]
    fn a_table_comes_out_in_its_shape_and_no_other() {
        let weights = Weights::from_bytes(file(&[("a.weight", &[2, 3], 1.5), ("b", &[4], -2.0)])).unwrap();
        assert_eq!(weights.table("a.weight", &[2, 3]).unwrap(), vec![1.5; 6]);
        assert_eq!(weights.table("b", &[4]).unwrap(), vec![-2.0; 4]);
        assert!(weights.table("a.weight", &[3, 2]).unwrap_err().contains("another shape"));
        assert!(weights.table("c", &[1]).unwrap_err().contains("missing"));
        // A name that is the end of another name is not that table.
        assert!(weights.table("weight", &[2, 3]).is_err());
    }

    #[test]
    fn a_file_that_is_cut_or_lies_about_itself_is_refused() {
        let whole = file(&[("a", &[8], 1.0)]);
        assert!(Weights::from_bytes(whole[..4].to_vec()).is_err());
        // The table ends after the file does.
        let cut = Weights::from_bytes(whole[..whole.len() - 1].to_vec()).unwrap();
        assert!(cut.table("a", &[8]).unwrap_err().contains("outside"));
        // A description that says it is longer than the file.
        let mut long = whole.clone();
        long[..8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(Weights::from_bytes(long).is_err());
        // A place that does not fit the shape.
        let lying = String::from_utf8_lossy(&whole).replace("[0, 32]", "[0, 28]").into_bytes();
        assert!(Weights::from_bytes(lying).unwrap().table("a", &[8]).is_err());
    }
}
