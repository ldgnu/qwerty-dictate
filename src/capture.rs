//! Streaming microphone capture: `parec` (with `pw-record` fallback), 16 kHz mono f32.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::{self, JoinHandle};

/// Samples per chunk sent to TinyASR: 1600 samples = 100 ms at 16 kHz.
pub const CHUNK_SAMPLES: usize = 1600;
const CHUNK_BYTES: usize = CHUNK_SAMPLES * 4;

pub struct AudioCapture {
    child: Child,
    reader: Option<JoinHandle<()>>,
    rx: Receiver<Vec<f32>>,
    pub backend: &'static str,
}

impl AudioCapture {
    /// Spawn capture from `source` (PipeWire/PulseAudio source name).
    pub fn spawn(source: &str) -> Result<AudioCapture, String> {
        match Self::spawn_with("parec", source) {
            Ok(cap) => Ok(cap),
            Err(parec_err) => Self::spawn_with("pw-record", source).map_err(|pw_err| {
                format!("parec failed ({parec_err}); pw-record failed ({pw_err})")
            }),
        }
    }

    fn spawn_with(backend: &'static str, source: &str) -> Result<AudioCapture, String> {
        let mut cmd = Command::new(backend);
        if backend == "parec" {
            cmd.arg(format!("--device={source}"))
                .args(["--format=float32le", "--rate=16000", "--channels=1"])
                .args(["--latency-msec=100", "--raw"]);
        } else {
            cmd.args(["--format", "f32", "--rate", "16000", "--channels", "1"])
                .args(["--latency", "100ms", "--target", source, "-"]);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot spawn {backend}: {e}"))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("{backend} has no stdout"))?;
        let (tx, rx) = channel::<Vec<f32>>();
        let reader = thread::spawn(move || {
            let mut buf: Vec<u8> = Vec::with_capacity(CHUNK_BYTES * 2);
            let mut tmp = [0u8; 4096];
            loop {
                match stdout.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        while buf.len() >= CHUNK_BYTES {
                            let chunk: Vec<f32> = buf[..CHUNK_BYTES]
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                                .collect();
                            if tx.send(chunk).is_err() {
                                return;
                            }
                            buf.drain(..CHUNK_BYTES);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            // Flush any remaining whole samples.
            let whole = buf.len() / 4 * 4;
            if whole > 0 {
                let chunk: Vec<f32> = buf[..whole]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                let _ = tx.send(chunk);
            }
        });
        Ok(AudioCapture {
            child,
            reader: Some(reader),
            rx,
            backend,
        })
    }

    pub fn receiver(&self) -> &Receiver<Vec<f32>> {
        &self.rx
    }

    /// Terminate the capture child and wait for the reader thread.
    pub fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop();
    }
}
