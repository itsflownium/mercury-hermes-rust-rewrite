//! A claim is durable before spawn. If a gateway loses the acknowledgement,
//! retrying the same tool call returns its result or an unknown disposition.
use anyhow::{Context, Result, ensure};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{BufReader, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
struct Claim {
    fingerprint: String,
    process: String,
}

#[derive(Clone)]
pub(super) struct Receipt {
    path: PathBuf,
    pub id: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Receipt {
    pub fn claim(
        dir: &Path,
        rewind_epoch: u64,
        turn: usize,
        call: &str,
        request: &super::Launch,
    ) -> Result<(Self, bool)> {
        ensure!(
            !call.is_empty(),
            "Terminal call requires a stable tool-call ID"
        );
        let claims = dir.join("process-claims");
        let results = dir.join("process-results");
        fs::create_dir_all(&claims)?;
        fs::create_dir_all(&results)?;
        let key = hex(digest(&SHA256, call.as_bytes()).as_ref());
        let name = if rewind_epoch == 0 {
            format!("{turn}-{key}.json")
        } else {
            format!("rewind-{rewind_epoch}-{turn}-{key}.json")
        };
        let path = claims.join(name);
        let fingerprint = hex(digest(&SHA256, &serde_json::to_vec(request)?).as_ref());
        let mut nonce = [0; 12];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| anyhow::anyhow!("Process ID unavailable"))?;
        let proposed = Claim {
            fingerprint: fingerprint.clone(),
            process: format!("proc_{}", hex(&nonce)),
        };
        let mut temp = tempfile::NamedTempFile::new_in(&claims)?;
        serde_json::to_writer(temp.as_file_mut(), &proposed)?;
        temp.as_file_mut().flush()?;
        temp.as_file().sync_all()?;
        let (saved, new) = match temp.persist_noclobber(&path) {
            Ok(_) => {
                #[cfg(unix)]
                File::open(&claims)?.sync_all()?;
                (proposed, true)
            }
            Err(e) => (Self::existing_claim(&path, e.error)?, false),
        };
        ensure!(
            saved.fingerprint == fingerprint,
            "Conflicting arguments for an existing terminal launch"
        );
        Ok((Self::for_id(dir, &saved.process)?, new))
    }

    fn existing_claim(path: &Path, error: std::io::Error) -> Result<Claim> {
        if error.kind() != ErrorKind::AlreadyExists {
            return Err(error.into());
        }
        Ok(serde_json::from_reader(BufReader::new(File::open(path)?))?)
    }

    pub fn for_id(dir: &Path, id: &str) -> Result<Self> {
        let token = id.strip_prefix("proc_").context("Invalid process ID")?;
        ensure!(
            token.len() == 24 && token.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid process ID"
        );
        Ok(Self {
            path: dir.join("process-results").join(format!("{id}.json")),
            id: id.to_owned(),
        })
    }

    pub fn save(&self, result: &Value) -> Result<()> {
        let parent = self.path.parent().context("Invalid result path")?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(tmp.as_file_mut(), result)?;
        tmp.as_file_mut().flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path)
            .context("Could not commit process receipt")?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    }

    pub fn read(&self) -> Result<Option<Value>> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        Self::decode_result(file).map(Some)
    }

    fn decode_result(input: impl Read) -> Result<Value> {
        Ok(serde_json::from_reader(BufReader::new(input))?)
    }

    pub fn unknown(&self) -> Value {
        json!({"session_id":self.id,"status":"unknown","error":"Previous launch has no confirmed outcome. Inspect its effects before starting another command."})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_readable_claim_does_not_mask_a_failed_publish() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("claim.json");
        fs::write(&path, br#"{"fingerprint":"saved","process":"original"}"#)?;
        let saved = Receipt::existing_claim(&path, ErrorKind::AlreadyExists.into())?;
        assert_eq!(saved.process, "original");
        let failure = Receipt::existing_claim(&path, ErrorKind::PermissionDenied.into());
        let error = failure.err().expect("permission failure must survive");
        assert_eq!(error.downcast_ref::<std::io::Error>().unwrap().kind(), ErrorKind::PermissionDenied);
        Ok(())
    }

    #[test]
    fn process_receipt_decodes_output_in_blocks() -> Result<()> {
        struct Counted<'a>(&'a [u8], usize);
        impl Read for Counted<'_> {
            fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
                self.1 += 1;
                self.0.read(bytes)
            }
        }

        let result = json!({"output": "界\n".repeat(16_384), "exit_code": 0});
        let data = serde_json::to_vec(&result)?;
        let mut input = Counted(&data, 0);
        assert_eq!(Receipt::decode_result(&mut input)?, result);
        assert!(input.1 <= data.len().div_ceil(4096) + 1);
        Ok(())
    }

    #[test]
    fn rereading_a_receipt_distinguishes_missing_replaced_and_damaged_results() -> Result<()> {
        let root = tempfile::tempdir()?;
        let receipt = Receipt::for_id(root.path(), "proc_0123456789abcdef01234567")?;
        assert_eq!(receipt.read()?, None);
        fs::create_dir(root.path().join("process-results"))?;
        for value in [json!({"status":"running"}), json!({"status":"completed","output":"done"})] {
            receipt.save(&value)?;
            assert_eq!(receipt.read()?, Some(value));
        }
        fs::write(&receipt.path, b"{} false")?;
        assert!(receipt.read().is_err());
        assert_eq!(fs::read(&receipt.path)?, b"{} false");
        Ok(())
    }
}
