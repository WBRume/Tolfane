use crate::{common::*, process};
static JOB: Mutex<Option<(String, Arc<AtomicBool>)>> = Mutex::new(None);
struct Reservation;
impl Drop for Reservation {
    fn drop(&mut self) {
        JOB.lock().take();
    }
}
const MAX: usize = 44 + 32000 * 60;
fn wav(text: &str) -> Result<Vec<u8>> {
    ensure!(text.len() <= MAX.div_ceil(3) * 4, "Invalid audio payload");
    let b = B64.decode(text).context("Invalid audio payload")?;
    let u32at = |i| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
    ensure!(
        (3244..=MAX).contains(&b.len())
            && b.len() % 2 == 0
            && &b[..4] == b"RIFF"
            && u32at(4) == b.len() - 8
            && &b[8..16] == b"WAVEfmt "
            && u32at(16) == 16
            && u32at(20) == 65537
            && u32at(24) == 16000
            && u32at(28) == 32000
            && u32at(32) == 1048578
            && &b[36..40] == b"data"
            && u32at(40) == b.len() - 44,
        "Expected 0.1–60 seconds of mono 16 kHz PCM16 WAV audio"
    );
    Ok(b)
}
fn transcript(output: &str) -> Result<String> {
    let tags = regex::Regex::new(r"<\|[^|]*\|>")?;
    for line in output.lines() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if let Some(text) = v["text"].as_str() {
                return Ok(tags.replace_all(text, "").trim().into());
            }
        }
    }
    bail!("Speech engine returned no transcript")
}
fn verify(root: &Path) -> Result<PathBuf> {
    let v = read(child(root, "manifest.json")?)?;
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    ensure!(
        v["model"] == "SenseVoice-Small"
            && v["quantization"] == "int8"
            && v["platform"] == crate::desktop_platform()
            && v["arch"] == arch,
        "Incorrect offline speech platform"
    );
    let exe = if cfg!(windows) {
        "bin/sherpa-onnx-offline.exe"
    } else {
        "bin/sherpa-onnx-offline"
    };
    let hashes = v["files"].as_object().context("Missing asset hashes")?;
    for file in [exe, "model.int8.onnx", "tokens.txt"] {
        ensure!(hashes.contains_key(file), "Missing {file}")
    }
    if cfg!(windows) {
        ensure!(
            hashes.contains_key("bin/onnxruntime.dll"),
            "Missing runtime"
        )
    }
    for (name, hash) in hashes {
        let mut f = fs::File::open(child(root, name)?)?;
        let mut digest = Sha256::new();
        ensure!(
            std::io::copy(&mut f, &mut digest)? > 0 && hex::encode(digest.finalize()) == *hash,
            "Invalid asset: {name}"
        );
    }
    child(root, exe)
}
fn recognize(root: &Path, text: &str, cancel: &AtomicBool) -> Result<Value> {
    let data = wav(text)?;
    let exe = verify(root).context("Offline speech is disabled or its assets are missing")?;
    let temp = tempfile::Builder::new()
        .prefix("speech-recorder-")
        .tempdir()?;
    let file = temp.path().join("input.wav");
    atomic(&file, data)?;
    ensure!(
        !cancel.load(Ordering::Acquire),
        "Speech recognition canceled"
    );
    let mut c = process::program(exe);
    c.current_dir(root)
        .args([
            "--tokens=tokens.txt",
            "--sense-voice-model=model.int8.onnx",
            "--sense-voice-language=auto",
            "--sense-voice-use-itn=1",
            "--num-threads=2",
            "--provider=cpu",
            "--debug=0",
        ])
        .arg(file);
    let o = process::capture(&mut c, None, cancel, 120)
        .context("Speech recognition timed out or was canceled")?;
    ensure!(
        !cancel.load(Ordering::Acquire),
        "Speech recognition canceled"
    );
    ensure!(
        o.status.success(),
        "Speech engine failed; check the local runtime and model files"
    );
    Ok(
        json!({"text":transcript(&format!("{}\n{}",String::from_utf8_lossy(&o.stdout),String::from_utf8_lossy(&o.stderr)))?}),
    )
}
pub fn execute(resources: &Path, name: &str, p: &Value) -> Result<Value> {
    let available = option_env!("SPEECH_BUILD_MODE") == Some("offline");
    let root = std::env::var_os("SPEECH_ASSETS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| resources.join("offline-speech"));
    match name {
        "status" => {
            let ready = available && verify(&root).is_ok();
            Ok(
                json!({"available":available,"ready":ready,"reason":if !available{"unavailable"}else if ready{"ready"}else{"missing_assets"}}),
            )
        }
        "cancel" => {
            let id = p["id"].as_str().context("Speech request id is required")?;
            if let Some((key, c)) = &*JOB.lock() {
                if key == id {
                    c.store(true, Ordering::Release)
                }
            }
            Ok(Value::Null)
        }
        "transcribe" => {
            ensure!(available, "Offline speech is not included in this build");
            let id = s(&p["id"]);
            ensure!(valid(id, 80) && !id.contains('_'), "Invalid speech request");
            let cancel = Arc::new(AtomicBool::new(false));
            {
                let mut job = JOB.lock();
                ensure!(job.is_none(), "Speech engine is busy");
                *job = Some((id.into(), cancel.clone()));
            }
            let _guard = Reservation;
            recognize(&root, s(&p["wavBase64"]), &cancel)
        }
        _ => bail!("Unknown speech command"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn samples(size: usize) -> Vec<u8> {
        let mut data = vec![0u8; 44 + size];
        data[..4].copy_from_slice(b"RIFF");
        data[8..16].copy_from_slice(b"WAVEfmt ");
        data[36..40].copy_from_slice(b"data");
        for (at, value) in [
            (4, size + 36),
            (16, 16),
            (20, 65537),
            (24, 16000),
            (28, 32000),
            (32, 1048578),
            (40, size),
        ] {
            data[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes());
        }
        data
    }
    #[test]
    fn wave_header_rate_channels_duration() {
        for size in [3200, 32000, MAX - 44] {
            assert!(wav(&B64.encode(samples(size))).is_ok());
        }
        for size in [0, 3198, 3201, MAX - 42] {
            assert!(wav(&B64.encode(samples(size))).is_err());
        }
        for at in [0, 4, 8, 12, 16, 20, 22, 24, 28, 32, 34, 36, 40] {
            let mut b = samples(3200);
            b[at] ^= 1;
            assert!(wav(&B64.encode(b)).is_err(), "{at}");
        }
        assert!(wav("?#").is_err());
    }
    #[test]
    fn engine_tags_and_failure() -> Result<()> {
        assert_eq!(
            transcript("log\n{\"text\":\"<|zh|><|NEUTRAL|> 你好 \"}")?,
            "你好"
        );
        assert!(transcript("no output").is_err());
        Ok(())
    }
    #[test]
    fn cancel_only_matching_request_releases_slot() -> Result<()> {
        let token = Arc::new(AtomicBool::new(false));
        *JOB.lock() = Some(("first".into(), token.clone()));
        let reservation = Reservation;
        for key in ["second", "first"] {
            execute(Path::new("."), "cancel", &json!({"id":key}))?;
            assert_eq!(token.load(Ordering::Acquire), key == "first");
        }
        drop(reservation);
        assert!(JOB.lock().is_none());
        Ok(())
    }
    #[test]
    fn asset_integrity_and_platform() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let mut m = json!({"model":"SenseVoice-Small","quantization":"int8","platform":crate::desktop_platform(),"arch":match std::env::consts::ARCH {"x86_64"=>"x64","aarch64"=>"arm64",a=>a},"files":{}});
        for file in [
            "model.int8.onnx",
            "tokens.txt",
            "bin/sherpa-onnx-offline.exe",
            "bin/sherpa-onnx-offline",
            "bin/onnxruntime.dll",
        ] {
            atomic(root.join(file), "data")?;
            m["files"][file] = json!(sha("data"));
        }
        let manifest = root.join("manifest.json");
        save(&manifest, &m)?;
        verify(root)?;
        fs::write(root.join("tokens.txt"), "tampered")?;
        assert!(verify(root).is_err());
        fs::write(root.join("tokens.txt"), "data")?;
        m["arch"] = json!("invalid");
        save(&manifest, &m)?;
        assert!(verify(root).is_err());

        Ok(())
    }
    #[test]
    fn offline_sample_when_supplied() -> Result<()> {
        let Some(wav_path) = std::env::var_os("SPEECH_TEST_WAV") else {
            return Ok(());
        };
        let root = std::env::var_os("SPEECH_ASSETS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .unwrap()
                    .join("offline-speech")
            });
        let text = B64.encode(fs::read(wav_path)?);
        let actual = recognize(&root, &text, &AtomicBool::new(false))?;
        assert!(s(&actual["text"]).contains("早上9点至下午5点"), "{actual}");
        assert!(recognize(&root, &text, &AtomicBool::new(true))
            .unwrap_err()
            .to_string()
            .contains("cancel"));
        Ok(())
    }
}
