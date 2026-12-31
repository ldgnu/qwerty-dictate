//! Model files: status and download/uncompress from HuggingFace (GitHub raw fallback).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const HF_BASE: &str = "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models";
pub const GH_BASE: &str = "https://raw.githubusercontent.com/dkaraush/tinyasr/main/models";

#[derive(Clone, Debug)]
pub struct ModelFile {
    pub label: &'static str,
    pub file_name: String,
    pub required: bool,
    pub expected_size: Option<u64>,
}

impl ModelFile {
    pub fn source_name(&self) -> String {
        format!("{}.gz", self.file_name)
    }

    pub fn target_path(&self, dir: &Path) -> PathBuf {
        dir.join(&self.file_name)
    }
}

pub fn files_for_model(model: &str) -> Vec<ModelFile> {
    let known_model = model == "en-es-it-pt";
    vec![
        ModelFile {
            label: "asr",
            file_name: format!("{model}.tzf"),
            required: true,
            expected_size: known_model.then_some(36_923_569),
        },
        ModelFile {
            label: "vad",
            file_name: "silero_vad.onnx".to_string(),
            required: true,
            expected_size: Some(2_204_103),
        },
        ModelFile {
            label: "lid",
            file_name: "tinylid.bin".to_string(),
            required: false,
            expected_size: Some(4_443_098),
        },
        ModelFile {
            label: "para",
            file_name: "tinypar.tpar".to_string(),
            required: false,
            expected_size: Some(809_036),
        },
    ]
}

#[derive(Clone, Debug)]
pub struct FileCheck {
    pub label: &'static str,
    pub path: PathBuf,
    pub required: bool,
    pub expected_size: Option<u64>,
    pub actual_size: Option<u64>,
    pub ok: bool,
}

pub fn check_models(model: &str, dir: &Path) -> (Vec<FileCheck>, bool) {
    let mut out = Vec::new();
    let mut all_required_ok = true;
    for f in files_for_model(model) {
        let path = f.target_path(dir);
        let actual = fs::metadata(&path).ok().map(|m| m.len());
        let ok = match actual {
            Some(len) if len > 0 => match f.expected_size {
                Some(exp) => len == exp,
                None => true,
            },
            _ => false,
        };
        if f.required && !ok {
            all_required_ok = false;
        }
        out.push(FileCheck {
            label: f.label,
            path,
            required: f.required,
            expected_size: f.expected_size,
            actual_size: actual,
            ok,
        });
    }
    (out, all_required_ok)
}

pub fn print_status(model: &str, dir: &Path) -> bool {
    let (checks, ok) = check_models(model, dir);
    println!("models dir: {}", dir.display());
    println!("model: {model}");
    for c in &checks {
        let kind = if c.required { "required" } else { "optional" };
        match (c.actual_size, c.expected_size) {
            (Some(actual), Some(_)) if c.ok => {
                println!(
                    "  [ok]      {} {} ({} bytes)",
                    c.label,
                    c.file_name(&c.path),
                    actual
                );
            }
            (Some(actual), Some(exp)) => {
                println!(
                    "  [size]    {} {}: {} bytes, expected {} ({} bytes)",
                    c.label,
                    c.path.display(),
                    actual,
                    exp,
                    kind
                );
            }
            (Some(actual), None) => {
                println!(
                    "  [ok]      {} {} ({} bytes, {}; size not pinned)",
                    c.label,
                    c.path.display(),
                    actual,
                    kind
                );
            }
            (None, _) => {
                println!("  [missing] {} {} ({})", c.label, c.path.display(), kind);
            }
        }
    }
    ok
}

impl FileCheck {
    fn file_name(&self, path: &Path) -> String {
        path.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    }
}

pub fn download_models(model: &str, dir: &Path, force: bool) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    for f in files_for_model(model) {
        let target = f.target_path(dir);
        if !force && file_is_valid(&f, &target) {
            println!(
                "[skip] {} already present ({})",
                f.file_name,
                target.display()
            );
            continue;
        }
        download_one(&f, dir)?;
    }
    Ok(())
}

fn file_is_valid(f: &ModelFile, target: &Path) -> bool {
    let Ok(meta) = fs::metadata(target) else {
        return false;
    };
    let len = meta.len();
    if len == 0 {
        return false;
    }
    match f.expected_size {
        Some(exp) => len == exp,
        None => true,
    }
}

fn download_one(f: &ModelFile, dir: &Path) -> Result<(), String> {
    let source = f.source_name();
    let gz_path = dir.join(format!(".{source}.part"));
    let raw_path = dir.join(format!(".{}.part", f.file_name));
    let target = f.target_path(dir);
    let _ = fs::remove_file(&gz_path);
    let _ = fs::remove_file(&raw_path);

    let urls = [format!("{HF_BASE}/{source}"), format!("{GH_BASE}/{source}")];
    let mut last_err = String::new();
    let mut downloaded = false;
    for url in &urls {
        println!("[get] {url}");
        match Command::new("curl")
            .args(["-fL", "--retry", "3", "--connect-timeout", "20", "-o"])
            .arg(&gz_path)
            .arg(url)
            .stdin(Stdio::null())
            .output()
        {
            Ok(out) if out.status.success() => {
                downloaded = true;
                break;
            }
            Ok(out) => {
                last_err = format!(
                    "curl {url} exited with {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(e) => {
                last_err = format!("cannot run curl for {url}: {e}");
            }
        }
        let _ = fs::remove_file(&gz_path);
    }
    if !downloaded {
        return Err(format!("failed to download {source}: {last_err}"));
    }

    let out_file = File::create(&raw_path)
        .map_err(|e| format!("cannot create {}: {e}", raw_path.display()))?;
    let status = Command::new("gzip")
        .args(["-dc"])
        .arg(&gz_path)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cannot run gzip: {e}"))?;
    let _ = fs::remove_file(&gz_path);
    if !status.status.success() {
        let _ = fs::remove_file(&raw_path);
        return Err(format!(
            "gzip failed for {source}: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    let len = fs::metadata(&raw_path).map(|m| m.len()).unwrap_or(0);
    if let Some(exp) = f.expected_size
        && len != exp
    {
        let _ = fs::remove_file(&raw_path);
        return Err(format!(
            "{} decompressed to {len} bytes, expected {exp}",
            f.file_name
        ));
    }
    fs::rename(&raw_path, &target)
        .map_err(|e| format!("cannot move {} into place: {e}", f.file_name))?;
    println!("[ok] {} -> {} ({len} bytes)", f.file_name, target.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_sized(path: &Path, size: u64) {
        let f = File::create(path).unwrap();
        f.set_len(size).unwrap();
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qwerty-dictate-models-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn status_reports_missing_and_present() {
        let dir = temp_dir("status");
        let (checks, ok) = check_models("test-pack", &dir);
        assert!(!ok);
        assert_eq!(checks.len(), 4);
        assert!(checks.iter().all(|c| c.actual_size.is_none()));

        fs::write(dir.join("test-pack.tzf"), b"asr").unwrap();
        make_sized(&dir.join("silero_vad.onnx"), 2_204_103);
        let (_, ok) = check_models("test-pack", &dir);
        assert!(ok);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn known_model_checks_exact_size() {
        let dir = temp_dir("size");
        fs::write(dir.join("en-es-it-pt.tzf"), b"small").unwrap();
        fs::write(dir.join("silero_vad.onnx"), vec![0u8; 2_204_103]).unwrap();
        let (checks, ok) = check_models("en-es-it-pt", &dir);
        assert!(!ok);
        assert!(!checks[0].ok);
        assert!(checks[1].ok);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_skips_valid_existing_files() {
        let dir = temp_dir("skip");
        fs::write(dir.join("test-pack.tzf"), b"asr").unwrap();
        make_sized(&dir.join("silero_vad.onnx"), 2_204_103);
        make_sized(&dir.join("tinylid.bin"), 4_443_098);
        make_sized(&dir.join("tinypar.tpar"), 809_036);
        // No network needed: all four files are already valid.
        download_models("test-pack", &dir, false).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
