//! Read a saved JSON file in blocks. `serde_json` asks its reader for one byte at a time, and on a
//! plain file each of those is a system call.
use serde::de::DeserializeOwned;
use std::io::{BufReader, Read};

pub fn read<T: DeserializeOwned>(file: impl Read) -> serde_json::Result<T> {
    serde_json::from_reader(BufReader::new(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    struct Counted<'a> {
        bytes: &'a [u8],
        reads: &'a std::cell::Cell<usize>,
    }

    impl Read for Counted<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.reads.set(self.reads.get() + 1);
            self.bytes.read(buffer)
        }
    }

    #[test]
    fn a_saved_file_is_read_in_blocks_and_still_checked_to_its_end() {
        let saved = json!({"items": vec!["saved setting"; 1000]});
        let text = serde_json::to_vec(&saved).unwrap();
        let reads = std::cell::Cell::new(0);
        assert_eq!(read::<Value>(Counted { bytes: &text, reads: &reads }).unwrap(), saved);
        assert!(reads.get() <= text.len() / 8192 + 2, "{} reads for {} bytes", reads.get(), text.len());
        assert!(read::<Value>(&b"{} extra"[..]).is_err());
        assert!(read::<Value>(&b"{"[..]).is_err());
    }
}
