//! Optional helper that asks a local model (through Ollama) what a file or folder is.
//! Everything stays on the computer: the app only talks to Ollama on localhost.

use std::io::{BufRead, BufReader, Read};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::win::CREATE_NO_WINDOW;

/// Small, permissively licensed, and runs on an ordinary laptop CPU with 8 GB of RAM.
pub const RECOMMENDED_MODEL: &str = "phi3.5";
pub const RECOMMENDED_SIZE: &str = "2.2 GB";
pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:11434";

const SYSTEM: &str = "You help people free disk space on Windows safely. You get facts about one file or folder \
on their PC. Answer in at most 6 short bullet points: what it most likely is; whether removing it is safe; and \
end with one line 'Recommendation: X' where X is one of KEEP, MOVE TO ANOTHER DRIVE, UNINSTALL VIA SETTINGS, \
CLEAR CONTENTS, SAFE TO DELETE. Installers and archives (.exe, .msi, .zip, .rar, .iso) in Downloads or on the \
Desktop are usually SAFE TO DELETE once the program is installed or the files are extracted; say that condition. \
Caches and temp folders are CLEAR CONTENTS. If you are not sure what it is, say so and recommend KEEP. Never suggest \
deleting Windows, Program Files, driver or system files by hand. Be brief and plain.";

#[derive(Serialize, Deserialize, Clone)]
pub struct Config {
    pub endpoint: String,
    pub model: String,
}

impl Default for Config {
    fn default() -> Self {
        Self { endpoint: DEFAULT_ENDPOINT.into(), model: RECOMMENDED_MODEL.into() }
    }
}

fn config_path() -> PathBuf {
    PathBuf::from(std::env::var("APPDATA").unwrap_or_else(|_| ".".into())).join("WindowDiskManager").join("config.json")
}

impl Config {
    pub fn load() -> Self {
        std::fs::read_to_string(config_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let p = config_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, serde_json::to_string_pretty(self).unwrap_or_default());
    }
}

#[derive(Clone)]
pub enum Models {
    Checking,
    /// Ollama answered: installed models with their size.
    Ready(Vec<(String, u64)>),
    /// Ollama isn't reachable; the flag says whether the program is installed.
    Offline { installed: bool },
}

#[derive(Default, Clone)]
pub struct Pull {
    pub active: bool,
    pub model: String,
    pub status: String,
    pub completed: u64,
    pub total: u64,
    pub error: Option<String>,
}

pub struct Assistant {
    pub config: Config,
    pub models: Arc<Mutex<Models>>,
    pub answer: Arc<Mutex<String>>,
    pub topic: String,
    pub busy: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    pub pull: Arc<Mutex<Pull>>,
}

fn agent(timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(3)))
        .timeout_global(timeout)
        .http_status_as_error(false)
        .build()
        .into()
}

fn post_json(endpoint: &str, path: &str, body: &Value, timeout: Option<Duration>) -> Result<impl Read, String> {
    let resp = agent(timeout)
        .post(format!("{endpoint}{path}"))
        .header("Content-Type", "application/json")
        .send(body.to_string())
        .map_err(|e| format!("Couldn't reach Ollama: {e}"))?;
    let status = resp.status();
    let reader = resp.into_body().into_reader();
    if !status.is_success() {
        let mut msg = String::new();
        let _ = BufReader::new(reader).read_to_string(&mut msg);
        let detail = serde_json::from_str::<Value>(&msg).ok().and_then(|v| v["error"].as_str().map(String::from)).unwrap_or(msg);
        return Err(format!("Ollama error ({status}): {detail}"));
    }
    Ok(reader)
}

pub fn ollama_installed() -> bool {
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    PathBuf::from(local).join(r"Programs\Ollama\ollama.exe").exists()
        || Command::new("ollama").arg("--version").creation_flags(CREATE_NO_WINDOW).output().is_ok()
}

impl Assistant {
    pub fn new() -> Self {
        let a = Self {
            config: Config::load(),
            models: Arc::new(Mutex::new(Models::Checking)),
            answer: Arc::default(),
            topic: String::new(),
            busy: Arc::default(),
            stop: Arc::default(),
            pull: Arc::default(),
        };
        a.refresh();
        a
    }

    pub fn refresh(&self) {
        refresh_into(self.models.clone(), self.config.endpoint.clone());
    }

    pub fn installed_models(&self) -> Vec<(String, u64)> {
        match &*self.models.lock().unwrap() {
            Models::Ready(m) => m.clone(),
            _ => Vec::new(),
        }
    }

    /// True when Ollama runs and the chosen model is downloaded.
    pub fn ready(&self) -> bool {
        let want = &self.config.model;
        self.installed_models().iter().any(|(n, _)| n == want || n.strip_suffix(":latest") == Some(want.as_str()))
    }

    pub fn start_ollama(&self) {
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let app = PathBuf::from(local).join(r"Programs\Ollama\ollama app.exe");
        if app.exists() {
            let _ = Command::new(app).spawn();
        } else {
            let _ = Command::new("ollama").arg("serve").creation_flags(CREATE_NO_WINDOW).spawn();
        }
        let models = self.models.clone();
        let endpoint = self.config.endpoint.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            refresh_into(models, endpoint);
        });
    }

    pub fn ask(&mut self, topic: String, facts: String) {
        if self.busy.load(Ordering::Relaxed) {
            return;
        }
        self.topic = topic;
        self.busy.store(true, Ordering::Relaxed);
        self.stop.store(false, Ordering::Relaxed);
        *self.answer.lock().unwrap() = String::new();
        let (answer, busy, stop) = (self.answer.clone(), self.busy.clone(), self.stop.clone());
        let cfg = self.config.clone();
        std::thread::spawn(move || {
            let body = json!({
                "model": cfg.model, "system": SYSTEM, "prompt": facts, "stream": true,
                "options": {"temperature": 0.2, "num_ctx": 4096}
            });
            match post_json(&cfg.endpoint, "/api/generate", &body, None) {
                Err(e) => *answer.lock().unwrap() = e,
                Ok(reader) => {
                    for line in BufReader::new(reader).lines() {
                        if stop.load(Ordering::Relaxed) {
                            answer.lock().unwrap().push_str(" …(stopped)");
                            break;
                        }
                        let Ok(line) = line else { break };
                        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                        if let Some(err) = v["error"].as_str() {
                            answer.lock().unwrap().push_str(&format!("\nOllama error: {err}"));
                            break;
                        }
                        if let Some(t) = v["response"].as_str() {
                            answer.lock().unwrap().push_str(t);
                        }
                        if v["done"].as_bool() == Some(true) {
                            break;
                        }
                    }
                }
            }
            busy.store(false, Ordering::Relaxed);
        });
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn download(&self, model: &str) {
        if self.pull.lock().unwrap().active {
            return;
        }
        *self.pull.lock().unwrap() = Pull { active: true, model: model.into(), status: "Starting…".into(), ..Default::default() };
        let pull = self.pull.clone();
        let endpoint = self.config.endpoint.clone();
        let model = model.to_string();
        let models = self.models.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<(), String> {
                let body = json!({"model": model, "stream": true});
                let reader = post_json(&endpoint, "/api/pull", &body, None)?;
                for line in BufReader::new(reader).lines() {
                    let line = line.map_err(|e| e.to_string())?;
                    let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                    if let Some(err) = v["error"].as_str() {
                        return Err(err.to_string());
                    }
                    let mut p = pull.lock().unwrap();
                    if let Some(s) = v["status"].as_str() {
                        p.status = s.to_string();
                    }
                    if let (Some(c), Some(t)) = (v["completed"].as_u64(), v["total"].as_u64()) {
                        p.completed = c;
                        p.total = t;
                    }
                }
                Ok(())
            })();
            {
                let mut p = pull.lock().unwrap();
                p.active = false;
                match result {
                    Ok(()) => p.status = "Downloaded".into(),
                    Err(e) => p.error = Some(e),
                }
            }
            refresh_into(models, endpoint);
        });
    }
}

fn refresh_into(models: Arc<Mutex<Models>>, endpoint: String) {
    *models.lock().unwrap() = Models::Checking;
    std::thread::spawn(move || {
        let result = (|| -> Result<Vec<(String, u64)>, String> {
            let mut resp = agent(Some(Duration::from_secs(4)))
                .get(format!("{endpoint}/api/tags"))
                .call()
                .map_err(|e| e.to_string())?;
            let text = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
            let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            Ok(v["models"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|m| Some((m["name"].as_str()?.to_string(), m["size"].as_u64().unwrap_or(0))))
                        .collect()
                })
                .unwrap_or_default())
        })();
        *models.lock().unwrap() = match result {
            Ok(list) => Models::Ready(list),
            Err(_) => Models::Offline { installed: ollama_installed() },
        };
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Needs Ollama running with the recommended model: `cargo test -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn recommended_model_answers() {
        let mut a = Assistant::new();
        a.config = Config::default();
        let start = Instant::now();
        while matches!(*a.models.lock().unwrap(), Models::Checking) && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(a.ready(), "Ollama isn't running or {RECOMMENDED_MODEL} isn't downloaded");
        a.ask(
            "test".into(),
            concat!(
                r"Path: C:\Users\me\Downloads\st-stm32cubeide_1.15.1_x86_64.exe",
                "\nType: file\nSize: 1012.8 MB\nLast modified: 2024-04-18\n"
            )
            .into(),
        );
        while a.busy.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(300) {
            std::thread::sleep(Duration::from_millis(200));
        }
        let answer = a.answer.lock().unwrap().clone();
        println!("--- {RECOMMENDED_MODEL} answered in {:.1}s ---\n{answer}", start.elapsed().as_secs_f32());
        assert!(!a.busy.load(Ordering::Relaxed), "timed out");
        assert!(answer.to_lowercase().contains("recommendation"), "unexpected answer: {answer}");
    }
}
