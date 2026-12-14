use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::import::ImportIndex;
use crate::model::{Permission, Target, Thread, new_id, now};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    #[serde(default)]
    pub threads: Vec<String>,
    #[serde(default = "yes")]
    pub expanded: bool,
    #[serde(default)]
    pub added: i64,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub default_target: Target,
    #[serde(default)]
    pub permission: Permission,
    #[serde(default)]
    pub claude_bin: Option<String>,
    #[serde(default)]
    pub codex_bin: Option<String>,
    #[serde(default = "threshold")]
    pub limit_threshold: f64,
    #[serde(default)]
    pub last_thread: Option<String>,
    #[serde(default = "yes")]
    pub sidebar: bool,
    #[serde(default = "yes")]
    pub lossless: bool,
    #[serde(default = "yes")]
    pub auto_update: bool,
}

fn threshold() -> f64 {
    92.0
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            default_target: Target::default(),
            permission: Permission::default(),
            claude_bin: None,
            codex_bin: None,
            limit_threshold: threshold(),
            last_thread: None,
            sidebar: true,
            lossless: true,
            auto_update: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct State {
    #[serde(default)]
    pub catalog: HashMap<String, Vec<crate::bus::ModelInfo>>,
    #[serde(default)]
    pub catalog_at: i64,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub settings: Settings,
}

#[derive(Default)]
struct Dirty {
    threads: HashSet<String>,
    state: bool,
    imports: bool,
}

enum Job {
    Write(PathBuf, Vec<u8>),
    Thread(PathBuf, Box<Thread>),
    Remove(PathBuf),
}

fn run_job(job: Job) {
    match job {
        Job::Write(path, bytes) => {
            let _ = write_atomic(&path, &bytes);
        }
        Job::Thread(path, thread) => {
            if let Ok(bytes) = serde_json::to_vec(&thread) {
                let _ = write_atomic(&path, &bytes);
            }
        }
        Job::Remove(path) => {
            let _ = fs::remove_file(path);
        }
    }
}

pub struct Store {
    pub root: PathBuf,
    pub state: State,
    pub threads: HashMap<String, Thread>,
    pub imports: ImportIndex,
    dirty: RefCell<Dirty>,
    writer: Option<mpsc::Sender<Job>>,
    worker: Option<JoinHandle<()>>,
}

fn spawn_writer() -> (mpsc::Sender<Job>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<Job>();
    let handle = std::thread::spawn(move || {
        for job in rx {
            run_job(job);
        }
    });
    (tx, handle)
}

impl Drop for Store {
    fn drop(&mut self) {
        self.flush(usize::MAX);
        self.writer.take();
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl Store {
    pub fn open() -> Result<Store> {
        Store::open_at(crate::vault::data_root())
    }

    pub fn open_at(root: PathBuf) -> Result<Store> {
        crate::vault::init(root.join("vault"));
        fs::create_dir_all(root.join("threads"))?;
        let state_path = root.join("state.json");
        let state: State = match fs::read_to_string(&state_path) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
            Err(_) => State::default(),
        };
        let mut threads = HashMap::new();
        if let Ok(rd) = fs::read_dir(root.join("threads")) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(s) = fs::read_to_string(&p)
                    && let Ok(t) = serde_json::from_str::<Thread>(&s)
                {
                    threads.insert(t.id.clone(), t);
                }
            }
        }
        let imports = fs::read_to_string(root.join("imports.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let (writer, worker) = spawn_writer();
        let mut store = Store {
            root,
            state,
            threads,
            imports,
            dirty: RefCell::new(Dirty::default()),
            writer: Some(writer),
            worker: Some(worker),
        };
        store.repair();
        Ok(store)
    }

    fn repair(&mut self) {
        let known: Vec<String> = self.threads.keys().cloned().collect();
        for p in &mut self.state.projects {
            p.threads.retain(|t| known.contains(t));
        }
        let listed: Vec<String> = self
            .state
            .projects
            .iter()
            .flat_map(|p| p.threads.clone())
            .collect();
        let mut orphans: Vec<&Thread> = self
            .threads
            .values()
            .filter(|t| !listed.contains(&t.id))
            .collect();
        orphans.sort_by_key(|t| -t.created);
        let adds: Vec<(String, String)> = orphans
            .iter()
            .map(|t| (t.project.clone(), t.id.clone()))
            .collect();
        for (project, id) in adds {
            if let Some(p) = self.state.projects.iter_mut().find(|p| p.id == project) {
                p.threads.push(id);
            }
        }
    }

    pub fn save_state(&self) {
        self.dirty.borrow_mut().state = true;
    }

    pub fn save_thread(&self, id: &str) {
        self.dirty.borrow_mut().threads.insert(id.to_string());
    }

    pub fn save_imports(&self) {
        self.dirty.borrow_mut().imports = true;
    }

    fn send(&self, job: Job) {
        let job = match &self.writer {
            Some(w) => match w.send(job) {
                Ok(()) => return,
                Err(mpsc::SendError(job)) => job,
            },
            None => job,
        };
        run_job(job);
    }

    pub fn pending(&self) -> bool {
        let d = self.dirty.borrow();
        d.state || d.imports || !d.threads.is_empty()
    }

    pub fn flush(&self, budget: usize) {
        let mut d = self.dirty.borrow_mut();
        if d.state {
            d.state = false;
            self.send(Job::Write(
                self.root.join("state.json"),
                serde_json::to_vec_pretty(&self.state).unwrap_or_default(),
            ));
        }
        if d.imports {
            d.imports = false;
            self.send(Job::Write(
                self.root.join("imports.json"),
                serde_json::to_vec(&self.imports).unwrap_or_default(),
            ));
        }
        let mut spent = 0usize;
        let ids: Vec<String> = d.threads.iter().cloned().collect();
        for id in ids {
            if spent >= budget {
                break;
            }
            d.threads.remove(&id);
            if let Some(t) = self.threads.get(&id) {
                spent += t.messages.len() * 512 + 1;
                self.send(Job::Thread(
                    self.root.join("threads").join(format!("{id}.json")),
                    Box::new(t.clone()),
                ));
            }
        }
    }

    pub fn own(&mut self, native: &str) {
        if self.imports.owned.insert(native.to_string()) {
            self.save_imports();
        }
    }

    pub fn insert_thread(&mut self, thread: Thread) {
        let id = thread.id.clone();
        if let Some(p) = self
            .state
            .projects
            .iter_mut()
            .find(|p| p.id == thread.project)
        {
            p.threads.push(id.clone());
        }
        self.threads.insert(id.clone(), thread);
        self.save_thread(&id);
    }

    pub fn add_project(&mut self, raw: &str) -> Result<String> {
        self.ensure_project(raw, true)
    }

    pub fn ensure_project(&mut self, raw: &str, expanded: bool) -> Result<String> {
        let path = expand(raw.trim());
        let path = crate::platform::real_path(&path)
            .with_context(|| format!("{} not found", path.display()))?;
        if !path.is_dir() {
            bail!("{} is not a directory", path.display());
        }
        if let Some(p) = self.state.projects.iter().find(|p| p.path == path) {
            return Ok(p.id.clone());
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let id = new_id();
        self.state.projects.insert(
            0,
            Project {
                id: id.clone(),
                name,
                path,
                threads: Vec::new(),
                expanded,
                added: now(),
            },
        );
        self.save_state();
        Ok(id)
    }

    pub fn new_thread(&mut self, project: &str) -> Option<String> {
        let target = self.state.settings.default_target.clone();
        let permission = self.state.settings.permission;
        let p = self.state.projects.iter_mut().find(|p| p.id == project)?;
        let id = new_id();
        let t = now();
        p.threads.insert(0, id.clone());
        p.expanded = true;
        self.threads.insert(
            id.clone(),
            Thread {
                id: id.clone(),
                project: project.to_string(),
                title: "New chat".into(),
                created: t,
                updated: t,
                target,
                permission,
                messages: Vec::new(),
                bindings: Vec::new(),
                stats: Default::default(),
            },
        );
        self.save_thread(&id);
        self.save_state();
        Some(id)
    }

    pub fn delete_thread(&mut self, id: &str) {
        self.threads.remove(id);
        for p in &mut self.state.projects {
            p.threads.retain(|t| t != id);
        }
        self.dirty.borrow_mut().threads.remove(id);
        self.send(Job::Remove(
            self.root.join("threads").join(format!("{id}.json")),
        ));
        self.save_state();
    }

    pub fn project(&self, id: &str) -> Option<&Project> {
        self.state.projects.iter().find(|p| p.id == id)
    }

    pub fn project_of(&self, thread: &str) -> Option<&Project> {
        self.threads
            .get(thread)
            .and_then(|t| self.project(&t.project))
    }
}

pub fn expand(raw: &str) -> PathBuf {
    if raw == "~" {
        return dirs::home_dir().unwrap_or_default();
    }
    if let Some(rest) = raw
        .strip_prefix('~')
        .and_then(|r| r.strip_prefix(crate::platform::has_separator))
    {
        return dirs::home_dir().unwrap_or_default().join(rest);
    }
    PathBuf::from(raw)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}
