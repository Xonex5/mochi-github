//! What was already said, kept across restarts in
//! `$XDG_STATE_HOME/mochi/github.json`, so nothing is said twice.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// How many notifications, and how many failed runs, to remember.
const KEPT: usize = 500;
/// How many red branches to remember, and for how long.
const RED: usize = 200;
const RED_FOR: i64 = 30 * 86_400;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// Notifications up to this moment are old news; 0 before the first
    /// reading.
    threads_from: i64,
    /// Runs up to this moment are old news; 0 before the first start.
    runs_from: i64,
    /// Each notification seen, by id, with when it last changed.
    threads: BTreeMap<String, i64>,
    /// Each failed run seen, as `id/attempt`, with when it ended.
    runs: BTreeMap<String, i64>,
    /// The branches whose last finished run failed.
    red: BTreeMap<String, Red>,
    /// Failures said from a notification alone, whose run wasn't found.
    told: Vec<Told>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Red {
    pub repo: String,
    /// The number of the run that failed.
    pub number: u64,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Told {
    pub repo: String,
    pub workflow: String,
    pub branch: String,
    pub attempt: u64,
    pub at: i64,
}

impl Memory {
    /// Whether the notifications were ever read.
    pub fn knows_threads(&self) -> bool {
        self.threads_from > 0
    }

    /// Makes everything up to `at` old news for the notifications.
    pub fn threads_from(&mut self, at: i64) {
        self.threads_from = self.threads_from.max(at);
    }

    /// The first start: what failed before it is old news.
    pub fn start(&mut self, now: i64) {
        if self.runs_from == 0 {
            self.runs_from = now;
        }
    }

    /// Notes a notification, and says whether it's news.
    pub fn see_thread(&mut self, id: &str, at: i64) -> bool {
        let known = self.threads.get(id).copied().unwrap_or(self.threads_from);
        if at > known {
            self.threads.insert(id.to_owned(), at);
        }
        at > known
    }

    /// Notes a failed run, and says whether it's news.
    pub fn see_run(&mut self, id: u64, attempt: u64, at: i64) -> bool {
        at > self.runs_from && self.runs.insert(format!("{id}/{attempt}"), at).is_none()
    }

    pub fn tell(&mut self, told: Told) {
        self.told.push(told);
    }

    /// Whether a notification already said this failure; only once.
    pub fn was_told(&mut self, run: &Told) -> bool {
        let found = self.told.iter().position(|told| told.same(run));
        found.map(|index| self.told.remove(index)).is_some()
    }

    pub fn redden(&mut self, key: String, red: Red) {
        self.red.insert(key, red);
    }

    /// Whether a run that passed turns its branch green again.
    pub fn turns_green(&mut self, key: &str, number: u64) -> bool {
        let green = self.red.get(key).is_some_and(|red| number >= red.number);
        if green {
            self.red.remove(key);
        }
        green
    }

    /// The repositories with a red branch.
    pub fn red_repos(&self) -> impl Iterator<Item = &str> {
        self.red.values().map(|red| red.repo.as_str())
    }

    /// Forgets a repository that can't be read anymore.
    pub fn forget(&mut self, repo: &str) {
        self.red.retain(|_, red| red.repo != repo);
    }

    /// Drops the oldest of what's over the limits. What's dropped turns
    /// into old news by its date, so it isn't said again.
    pub fn trim(&mut self, now: i64) {
        let threads = trim(&mut self.threads, KEPT);
        self.threads_from = self.threads_from.max(threads);
        self.runs_from = self.runs_from.max(trim(&mut self.runs, KEPT));
        self.red.retain(|_, red| red.at > now - RED_FOR);
        while self.red.len() > RED {
            let oldest = self.red.iter().min_by_key(|(_, red)| red.at);
            let Some(key) = oldest.map(|(key, _)| key.clone()) else {
                break;
            };
            self.red.remove(&key);
        }
        self.told.retain(|told| told.at > now - 86_400);
        let extra = self.told.len().saturating_sub(RED);
        self.told.drain(..extra);
    }

    /// Reads the file: nothing when it's missing or broken.
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&text).unwrap_or_else(|error| {
            eprintln!("ignoring {}: {error}", path.display());
            Self::default()
        })
    }

    /// Writes a file beside `path`, then renames it over `path`: a crash
    /// leaves the old file whole. Only the user can read it, since it has
    /// repositories' names.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension("json.tmp");
        let _ = std::fs::remove_file(&temporary);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    }
}

impl Told {
    /// Whether both are about one run: a notification comes within minutes
    /// of the run's end.
    pub fn same(&self, other: &Self) -> bool {
        self.repo.eq_ignore_ascii_case(&other.repo)
            && self.workflow == other.workflow
            && self.branch == other.branch
            && self.attempt == other.attempt
            && (self.at - other.at).abs() <= 15 * 60
    }
}

/// Drops the oldest entries over `kept`, and gives the date of the newest
/// one dropped, or 0.
fn trim(entries: &mut BTreeMap<String, i64>, kept: usize) -> i64 {
    let extra = entries.len().saturating_sub(kept);
    if extra == 0 {
        return 0;
    }
    let mut dates: Vec<(i64, String)> = entries.iter().map(|(id, at)| (*at, id.clone())).collect();
    dates.sort();
    dates.truncate(extra);
    for (_, id) in &dates {
        entries.remove(id);
    }
    dates.last().map_or(0, |(at, _)| *at)
}

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state")
        });
    base.join("mochi/github.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_news_once_per_attempt() {
        let mut memory = Memory::default();
        memory.start(100);
        assert!(!memory.see_run(1, 1, 90), "failed before the first start");
        assert!(memory.see_run(2, 1, 110));
        assert!(!memory.see_run(2, 1, 110));
        assert!(memory.see_run(2, 2, 120));
    }

    #[test]
    fn it_stays_small_and_says_nothing_twice() {
        let mut memory = Memory::default();
        memory.start(1);
        memory.threads_from(1);
        for at in 2..2000 {
            assert!(memory.see_run(at as u64, 1, at));
            assert!(memory.see_thread(&at.to_string(), at));
            memory.trim(at);
        }
        assert_eq!(memory.runs.len(), KEPT);
        assert_eq!(memory.threads.len(), KEPT);
        assert!(!memory.see_run(5, 1, 5), "forgotten, and still old news");
        assert!(!memory.see_thread("5", 5));
    }

    #[test]
    fn an_older_run_passing_does_not_turn_a_branch_green() {
        let mut memory = Memory::default();
        let red = Red {
            repo: "octo/app".into(),
            number: 10,
            at: 1,
        };
        memory.redden("key".into(), red);
        assert!(!memory.turns_green("key", 9));
        assert!(memory.turns_green("key", 10), "its re-run passed");
        assert!(!memory.turns_green("key", 11), "said once");
    }

    #[test]
    fn it_comes_back_from_its_file() {
        let dir = std::env::temp_dir().join(format!("mochi-github-memory-{}", std::process::id()));
        let path = dir.join("github.json");
        assert_eq!(Memory::load(&path), Memory::default());
        let mut memory = Memory::default();
        memory.start(5);
        memory.see_run(9, 1, 10);
        memory.save(&path).unwrap();
        memory.save(&path).unwrap();
        assert_eq!(Memory::load(&path), memory);
        std::fs::write(&path, "{ broken").unwrap();
        assert_eq!(Memory::load(&path), Memory::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
