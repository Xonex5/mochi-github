//! Reads GitHub on a timer and works out what's new. It runs beside the
//! plugin's main loop, so a slow answer never holds up a click.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::Settings;
use crate::gh::{Fault, Gh, Response};
use crate::memory::{Memory, Red, Told};
use crate::model::{self, Kind, Repo, Run, Runs, Thread, User, moment, now};

/// How long to wait before trying again at most, after errors.
const LONGEST_WAIT: Duration = Duration::from_secs(15 * 60);
/// How often to look for `gh`, or for its account: nothing leaves the
/// machine for that.
const NO_GH: Duration = Duration::from_secs(5 * 60);
/// How often to check a repository where little happens, and to try again
/// what GitHub refused.
const RARELY: Duration = Duration::from_secs(60 * 60);
/// Pushed within this many seconds, a repository is checked every time.
const ACTIVE: i64 = 7 * 86_400;
/// Not pushed for longer, it isn't checked at all unless `repos` names it.
const DORMANT: i64 = 60 * 86_400;
/// Below this many requests left in the hour, the rest is for the user's
/// own `gh`.
const RESERVE: i64 = 200;
/// How many new notifications to look up per reading, for who did what.
const LOOKUPS: usize = 10;

/// What the views show.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    /// Whether GitHub answered at least once.
    pub ready: bool,
    pub fault: Option<Problem>,
    pub unread: Vec<Unread>,
    /// When the notifications were last read.
    pub read_at: Option<Instant>,
    /// More are unread than the first page has.
    pub more: bool,
    pub repos: Vec<RepoState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    Missing,
    SignedOut,
    Offline,
    Limited,
    /// The account can't read notifications; the runs still work.
    NoNotifications,
    Server,
}

impl Problem {
    pub fn text(self) -> &'static str {
        match self {
            Self::Missing => "The GitHub CLI isn't installed",
            Self::SignedOut => "The GitHub CLI isn't signed in",
            Self::Offline => "GitHub can't be reached",
            Self::Limited => "GitHub's rate limit is used up",
            Self::NoNotifications => "This account's token can't read notifications",
            Self::Server => "GitHub answered with an error",
        }
    }

    pub fn fix(self) -> &'static str {
        match self {
            Self::Missing => "Install gh, then run gh auth login",
            Self::SignedOut => "Run gh auth login in a terminal, then refresh",
            Self::Offline => "It tries again by itself",
            Self::Limited => "It goes on once GitHub allows it",
            Self::NoNotifications => "Run gh auth refresh -s notifications",
            Self::Server => "It tries again by itself",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Unread {
    pub id: String,
    pub repo: String,
    pub title: String,
    pub label: &'static str,
    pub icon: &'static str,
    pub at: i64,
    pub page: String,
}

/// A repository's last CI state, on its default branch when that has runs.
#[derive(Debug, Clone, PartialEq)]
pub struct RepoState {
    pub repo: String,
    /// `failed`, `running`, `passed` or `none`.
    pub state: &'static str,
    pub workflow: String,
    pub branch: String,
    pub at: i64,
    pub run: u64,
    pub page: String,
}

/// Something to say on the island.
#[derive(Debug, Clone, PartialEq)]
pub struct News {
    pub kind: Kind,
    pub repo: String,
    pub title: String,
    pub label: String,
    pub page: String,
}

/// What one round of reading gave.
#[derive(Debug)]
pub struct Update {
    pub view: View,
    pub news: Vec<News>,
    /// How many refreshes this answers, and with what.
    pub answers: u64,
    pub answer: Result<Option<String>, String>,
}

/// What the main loop asks for, by counting up.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Asks {
    pub refresh: u64,
    /// The network came back.
    pub online: u64,
}

/// A repository being checked, and what its last answer was.
#[derive(Debug, Default)]
struct Checked {
    runs: Vec<Run>,
    validator: Option<String>,
    /// When it was pushed as of the last check.
    pushed: Option<String>,
    at: Option<Instant>,
}

pub struct Watcher {
    gh: Gh,
    settings: Settings,
    memory: Memory,
    path: PathBuf,
    /// The least time between two checks of the runs, even when asked.
    gap: Duration,
    view: View,
    login: Option<String>,

    threads: Vec<Thread>,
    threads_validator: Option<String>,
    threads_at: Option<Instant>,
    /// The account can't read notifications.
    denied: bool,
    next_threads: Instant,
    /// What GitHub asks to wait between two readings.
    poll_interval: Duration,
    /// The pages of the runs behind CI notifications, by notification.
    run_pages: HashMap<String, String>,

    repos: Vec<Repo>,
    repos_validator: Option<String>,
    checked: BTreeMap<String, Checked>,
    /// Repositories named by the settings or red, that aren't in the list.
    extra: HashMap<String, Repo>,
    ci_at: Option<Instant>,
    next_ci: Instant,

    /// Rounds that failed in a row.
    failures: u32,
    paused_until: Option<Instant>,
    logged: Option<Problem>,
}

impl Watcher {
    pub fn new(gh: Gh, settings: Settings, path: PathBuf, gap: Duration) -> Self {
        let mut memory = Memory::load(&path);
        memory.start(now());
        let start = Instant::now();
        Self {
            gh,
            settings,
            memory,
            path,
            gap,
            view: View::default(),
            login: None,
            threads: Vec::new(),
            threads_validator: None,
            threads_at: None,
            denied: false,
            next_threads: start,
            poll_interval: Duration::from_secs(60),
            run_pages: HashMap::new(),
            repos: Vec::new(),
            repos_validator: None,
            checked: BTreeMap::new(),
            extra: HashMap::new(),
            ci_at: None,
            next_ci: start,
            failures: 0,
            paused_until: None,
            logged: None,
        }
    }

    /// Reads GitHub whenever something is due or asked, until nobody
    /// listens.
    pub async fn run(
        mut self,
        updates: mpsc::UnboundedSender<Update>,
        mut asks: watch::Receiver<Asks>,
    ) {
        let mut before = Asks::default();
        loop {
            let asked = *asks.borrow_and_update();
            let update = self.round(asked, asked.refresh != before.refresh).await;
            before = asked;
            if updates.send(update).is_err() {
                return;
            }
            loop {
                let due = self.due();
                tokio::select! {
                    () = tokio::time::sleep_until(due) => break,
                    changed = asks.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let now = *asks.borrow();
                        if now.refresh != before.refresh {
                            break;
                        }
                        // Back online: only worth a try when it was offline.
                        if now.online != before.online && self.view.fault == Some(Problem::Offline) {
                            self.paused_until = None;
                            self.failures = 0;
                            break;
                        }
                        before.online = now.online;
                    }
                }
            }
        }
    }

    fn due(&self) -> Instant {
        let next = if self.settings.ci_minutes == 0 {
            self.next_threads
        } else {
            self.next_threads.min(self.next_ci)
        };
        self.paused_until.map_or(next, |until| until.max(next))
    }

    /// One round: the notifications and the runs, each when due, or both
    /// when `asked`.
    async fn round(&mut self, asks: Asks, asked: bool) -> Update {
        let start = Instant::now();
        let paused = self.paused_until.filter(|until| *until > start);
        let limited = paused.is_some() && self.view.fault == Some(Problem::Limited);
        let mut news = Vec::new();
        let mut note = None;
        // A refresh tries again through an error's wait, never through the
        // rate limit's.
        if paused.is_none() || (asked && !limited) {
            self.paused_until = None;
            let before = self.memory.clone();
            let result = self.read(asked, &mut news, &mut note).await;
            self.settle(&result);
            self.memory.trim(now());
            if self.memory != before
                && let Err(error) = self.memory.save(&self.path)
            {
                eprintln!("cannot save {}: {error}", self.path.display());
            }
        }
        self.show();
        news.retain(|said| self.settings.says(said.kind));
        let answer = match (limited, self.view.fault) {
            (true, _) => Err(self.limited_text()),
            (_, Some(Problem::Limited)) => Err(self.limited_text()),
            (_, Some(problem)) => Err(format!("{}. {}.", problem.text(), problem.fix())),
            _ => Ok(note),
        };
        Update {
            view: self.view.clone(),
            news,
            answers: asks.refresh,
            answer,
        }
    }

    fn limited_text(&self) -> String {
        let left = self
            .paused_until
            .map_or(0, |until| (until - Instant::now()).as_secs() / 60 + 1);
        format!("GitHub's rate limit is used up: it reads again in {left} min.")
    }

    async fn read(
        &mut self,
        asked: bool,
        news: &mut Vec<News>,
        note: &mut Option<String>,
    ) -> Result<(), Fault> {
        let start = Instant::now();
        let mut fresh = Vec::new();
        let waited = self.threads_at.map(|at| start - at);
        if start >= self.next_threads || asked {
            // Even a click on refresh leaves GitHub the time it asks for.
            match waited.filter(|waited| *waited < self.poll_interval) {
                Some(waited) => {
                    *note = Some(format!(
                        "The notifications were read {} s ago, and GitHub asks for {} s between two readings.",
                        waited.as_secs(),
                        self.poll_interval.as_secs()
                    ));
                    self.next_threads = self.next_threads.max(start + self.poll_interval - waited);
                }
                None => fresh = self.read_threads().await?,
            }
        }

        // The new notifications are noted as seen: they're said even when
        // reading the runs fails.
        let mut done = HashMap::new();
        let result = self.read_ci(asked, start, &mut done, news).await;
        self.read_news(fresh, done, news).await;
        result
    }

    /// Checks the workflow runs, when due or asked, and notes in `done`
    /// which repositories it read.
    async fn read_ci(
        &mut self,
        asked: bool,
        start: Instant,
        done: &mut HashMap<String, bool>,
        news: &mut Vec<News>,
    ) -> Result<(), Fault> {
        let gap_over = self.ci_at.is_none_or(|at| start - at >= self.gap);
        let watched = self.settings.ci_minutes > 0;
        if watched && gap_over && (start >= self.next_ci || asked) {
            self.read_repos().await?;
            for repo in self.due_repos() {
                let read = self.read_runs(&repo, news).await?;
                done.insert(repo, read);
            }
            self.ci_at = Some(start);
            self.next_ci = start + self.settings.ci_interval();
        }
        Ok(())
    }

    /// Reads the notifications and gives the new ones.
    async fn read_threads(&mut self) -> Result<Vec<Thread>, Fault> {
        let response = self
            .get("notifications?per_page=50", self.threads_validator.clone())
            .await;
        let response = match response {
            Err(Fault::Denied) => {
                self.next_threads = Instant::now() + RARELY;
                self.threads.clear();
                self.threads_validator = None;
                self.denied = true;
                return Ok(Vec::new());
            }
            other => other?,
        };
        let start = Instant::now();
        self.threads_at = Some(start);
        if let Some(seconds) = response.number("x-poll-interval") {
            self.poll_interval = Duration::from_secs(seconds.clamp(0, 3600) as u64);
        }
        self.next_threads = start
            + self
                .settings
                .notifications_interval()
                .max(self.poll_interval);
        self.denied = false;
        if response.status == 304 {
            return Ok(Vec::new());
        }
        let threads: Vec<serde_json::Value> =
            serde_json::from_str(&response.body).map_err(|_| Fault::Server)?;
        self.threads_validator = response.validator();
        self.view.more = response.has_next();
        // One this plugin can't read is left out, not the whole list.
        self.threads = threads
            .into_iter()
            .filter_map(|thread| serde_json::from_value::<Thread>(thread).ok())
            .filter(|thread| model::is_repo(&thread.repository.full_name))
            .filter(|thread| self.settings.allows(&thread.repository.full_name))
            .collect();
        self.run_pages
            .retain(|id, _| self.threads.iter().any(|thread| &thread.id == id));

        let dates = |threads: &[Thread]| -> Vec<i64> {
            threads
                .iter()
                .map(|thread| moment(&thread.updated_at))
                .collect()
        };
        if !self.memory.knows_threads() {
            // The first reading ever: all of it is old news.
            let latest = dates(&self.threads).into_iter().max().unwrap_or_else(now);
            self.memory.threads_from(latest.max(1));
            return Ok(Vec::new());
        }
        let memory = &mut self.memory;
        let fresh = self
            .threads
            .iter()
            .filter(|thread| memory.see_thread(&thread.id, moment(&thread.updated_at)))
            .cloned()
            .collect();
        if self.view.more
            && let Some(oldest) = dates(&self.threads).into_iter().min()
        {
            // The next page moves up as this one is read: it isn't news then.
            self.memory.threads_from(oldest);
        }
        Ok(fresh)
    }

    /// Lists the repositories to check, the last pushed first.
    async fn read_repos(&mut self) -> Result<(), Fault> {
        let endpoint = if self.settings.repos.is_empty() {
            "user/repos?sort=pushed&per_page=30&affiliation=owner"
        } else {
            "user/repos?sort=pushed&per_page=100"
        };
        let response = match self.get(endpoint, self.repos_validator.clone()).await {
            // A token for some repositories only: `repos` still works.
            Err(Fault::Denied) => return Ok(()),
            other => other?,
        };
        if response.status != 304 {
            let repos: Vec<serde_json::Value> =
                serde_json::from_str(&response.body).map_err(|_| Fault::Server)?;
            self.repos_validator = response.validator();
            self.repos = repos
                .into_iter()
                .filter_map(|repo| serde_json::from_value::<Repo>(repo).ok())
                .filter(|repo| !repo.archived && !repo.disabled && model::is_repo(&repo.full_name))
                .collect();
        }
        Ok(())
    }

    /// The repositories whose runs to read this time: red ones and those
    /// pushed lately every time, quiet ones now and then.
    fn due_repos(&mut self) -> Vec<String> {
        let red: BTreeSet<String> = self
            .memory
            .red_repos()
            .filter(|repo| self.settings.allows(repo))
            .map(str::to_owned)
            .collect();
        // By name, each with whether it's named by the settings.
        let mut names: Vec<(String, bool)> = red.iter().map(|repo| (repo.clone(), true)).collect();
        for repo in &self.settings.repos {
            if model::is_repo(repo) {
                // As GitHub spells it, once that's known.
                let name = self.info(repo).map_or(repo, |info| &info.full_name);
                names.push((name.clone(), true));
            }
        }
        names.extend(
            self.repos
                .iter()
                .map(|repo| (repo.full_name.clone(), false)),
        );
        let mut seen = HashSet::new();
        names.retain(|(repo, _)| self.settings.allows(repo) && seen.insert(repo.to_lowercase()));

        let today = now();
        let mut watched = Vec::new();
        let mut due = Vec::new();
        for (repo, named) in names {
            if watched.len() >= self.settings.max_repos.max(red.len()) {
                break;
            }
            let info = self.info(&repo);
            let pushed = info.and_then(|info| info.pushed_at.clone());
            let age = pushed.as_deref().map_or(0, |pushed| today - moment(pushed));
            if age > DORMANT && !named {
                continue;
            }
            watched.push(repo.clone());
            let Some(checked) = self.checked.get(&repo) else {
                due.push(repo);
                continue;
            };
            // Without a push or a run going on, nothing much can change.
            let still = pushed == checked.pushed && !checked.runs.iter().any(Run::running);
            let quiet = still && (age > ACTIVE || checked.runs.is_empty()) && !red.contains(&repo);
            if !quiet || checked.at.is_none_or(|at| at.elapsed() >= RARELY) {
                due.push(repo);
            }
        }
        // One that left the list leaves the views.
        self.checked.retain(|repo, _| watched.contains(repo));
        self.extra
            .retain(|repo, _| watched.iter().any(|name| name.eq_ignore_ascii_case(repo)));
        due
    }

    fn info(&self, repo: &str) -> Option<&Repo> {
        self.repos
            .iter()
            .find(|info| info.full_name.eq_ignore_ascii_case(repo))
            .or_else(|| {
                self.extra
                    .values()
                    .find(|info| info.full_name.eq_ignore_ascii_case(repo))
            })
    }

    /// Reads a repository's last runs and adds what's new to `news`. Whether
    /// it could be read: one that can't doesn't stop the others.
    async fn read_runs(&mut self, repo: &str, news: &mut Vec<News>) -> Result<bool, Fault> {
        if self.info(repo).is_none() {
            // Not in the list: its default branch is asked for once.
            match self.get(&format!("repos/{repo}"), None).await {
                Ok(response) => {
                    if let Ok(info) = serde_json::from_str::<Repo>(&response.body) {
                        self.extra.insert(repo.to_owned(), info);
                    }
                }
                Err(Fault::Denied | Fault::Server) => {}
                Err(fault) => return Err(fault),
            }
        }
        let pushed = self.info(repo).and_then(|info| info.pushed_at.clone());
        let validator = self
            .checked
            .get(repo)
            .and_then(|checked| checked.validator.clone());
        let endpoint = format!("repos/{repo}/actions/runs?per_page=20&exclude_pull_requests=true");
        let response = match self.get(&endpoint, validator).await {
            Err(Fault::Denied) => {
                // Gone, or its Actions are off. Red no more, and asked again
                // in an hour.
                self.memory.forget(repo);
                self.checked.insert(
                    repo.to_owned(),
                    Checked {
                        pushed,
                        at: Some(Instant::now()),
                        ..Checked::default()
                    },
                );
                return Ok(false);
            }
            Err(Fault::Server) => return Ok(false),
            other => other?,
        };
        let checked = self.checked.entry(repo.to_owned()).or_default();
        checked.at = Some(Instant::now());
        checked.pushed = pushed;
        if response.status == 304 {
            return Ok(true);
        }
        let Ok(runs) = serde_json::from_str::<Runs>(&response.body) else {
            return Ok(false);
        };
        checked.validator = response.validator();
        checked.runs = runs.workflow_runs;
        news.extend(run_news(repo, &checked.runs, &mut self.memory));
        Ok(true)
    }

    /// Turns new notifications into news. A CI one has its repository's
    /// runs read, if they weren't just now, so the run is said once, with
    /// its own page, whichever source came first.
    async fn read_news(
        &mut self,
        fresh: Vec<Thread>,
        mut done: HashMap<String, bool>,
        news: &mut Vec<News>,
    ) {
        let mut lookups = 0;
        for thread in fresh {
            let repo = thread.repository.full_name.clone();
            if thread.is_ci() {
                let read = match done.get(&repo) {
                    Some(read) => *read,
                    // When it fails, the notification says it.
                    None => self.read_runs(&repo, news).await.unwrap_or(false),
                };
                done.insert(repo.clone(), read);
                if let Some(said) = self.ci_news(&thread) {
                    news.push(said);
                }
                continue;
            }
            if !self.settings.says(thread.kind()) {
                continue;
            }
            let mut event = model::Event::default();
            if lookups < LOOKUPS
                && let Some(endpoint) = thread.latest()
            {
                lookups += 1;
                // Without an answer the notice says less, that's all.
                if let Ok(response) = self.get(endpoint, None).await
                    && let Ok(latest) = serde_json::from_str::<model::Latest>(&response.body)
                {
                    event = latest.event(&thread);
                }
            }
            if self.settings.ignore_own
                && let Some(who) = &event.who
                && self.login().await.as_ref() == Some(who)
            {
                continue;
            }
            // The reason tells more than the event for these.
            let label = match thread.reason.as_str() {
                "review_requested" | "approval_requested" | "mention" | "team_mention"
                | "assign" => thread.label(),
                _ => event.what.unwrap_or(thread.label()),
            };
            news.push(News {
                kind: thread.kind(),
                label: match event.who {
                    Some(who) => format!("{label} · {who}"),
                    None => label.to_owned(),
                },
                title: thread.subject.title.clone(),
                page: event.page.unwrap_or_else(|| thread.page()),
                repo,
            });
        }
    }

    /// What to say for a CI notification: nothing when its run is known,
    /// from the runs.
    fn ci_news(&mut self, thread: &Thread) -> Option<News> {
        let repo = &thread.repository.full_name;
        let title = model::title_run(&thread.subject.title)?;
        if !title.failed {
            return None;
        }
        let told = Told {
            repo: repo.clone(),
            workflow: title.workflow.to_owned(),
            branch: title.branch.to_owned(),
            attempt: title.attempt,
            at: moment(&thread.updated_at),
        };
        let runs = self.checked.get(repo).map(|checked| &checked.runs);
        let run = runs
            .into_iter()
            .flatten()
            .find(|run| run.failed() && as_told(repo, run).same(&told));
        if let Some(run) = run {
            self.run_pages.insert(thread.id.clone(), run.page(repo));
            return None;
        }
        let said = News {
            kind: Kind::Ci,
            repo: repo.clone(),
            title: format!("{} on {}", title.workflow, title.branch),
            label: "CI failed".to_owned(),
            page: thread.page(),
        };
        self.memory.tell(told);
        Some(said)
    }

    /// The account's name, asked once.
    async fn login(&mut self) -> Option<String> {
        if self.login.is_none() {
            let response = self.get("user", None).await.ok()?;
            let user = serde_json::from_str::<User>(&response.body).ok()?;
            self.login = Some(user.login);
        }
        self.login.clone()
    }

    async fn get(&mut self, endpoint: &str, validator: Option<String>) -> Result<Response, Fault> {
        // Reached the reserve earlier in this round.
        if let Some(until) = self.paused_until {
            return Err(Fault::Limited(until - Instant::now()));
        }
        let response = self.gh.get(endpoint, validator.as_deref()).await?;
        self.view.ready = true;
        if response.number("x-ratelimit-limit").unwrap_or(0) > RESERVE * 5
            && response.number("x-ratelimit-remaining").unwrap_or(RESERVE) < RESERVE
        {
            let reset = response.number("x-ratelimit-reset").unwrap_or(0) - now();
            let wait = Duration::from_secs(reset.clamp(60, 3600) as u64);
            self.paused_until = Some(Instant::now() + wait);
        }
        Ok(response)
    }

    /// Notes how the round went: what to show, and when to try again.
    fn settle(&mut self, result: &Result<(), Fault>) {
        let start = Instant::now();
        let problem = match result {
            Ok(()) => {
                self.failures = 0;
                if self.paused_until.is_some() {
                    Some(Problem::Limited)
                } else {
                    self.denied.then_some(Problem::NoNotifications)
                }
            }
            Err(fault) => {
                self.failures = (self.failures + 1).min(10);
                let backoff =
                    (Duration::from_secs(60) * 2u32.pow(self.failures - 1)).min(LONGEST_WAIT);
                let (problem, wait) = match fault {
                    Fault::Missing => (Problem::Missing, NO_GH),
                    Fault::SignedOut => (Problem::SignedOut, NO_GH.max(backoff)),
                    Fault::Offline => (Problem::Offline, backoff),
                    // Longer each time it happens in a row.
                    Fault::Limited(wait) => (Problem::Limited, (*wait).max(backoff)),
                    Fault::Denied | Fault::Server => (Problem::Server, backoff),
                };
                self.paused_until = Some(start + wait);
                Some(problem)
            }
        };
        self.view.fault = problem;
        // Said once, when it changes. Being offline is nothing to log.
        if problem != self.logged {
            if let Some(problem) = problem.filter(|problem| *problem != Problem::Offline) {
                eprintln!("{}. {}.", problem.text(), problem.fix());
            }
            self.logged = problem;
        }
    }

    /// Works out what the views show from what was read.
    fn show(&mut self) {
        self.view.read_at = self.threads_at;
        self.view.unread = self
            .threads
            .iter()
            .map(|thread| Unread {
                id: thread.id.clone(),
                repo: thread.repository.full_name.clone(),
                title: thread.subject.title.clone(),
                label: thread.label(),
                icon: thread.kind().icon(),
                at: moment(&thread.updated_at),
                page: self
                    .run_pages
                    .get(&thread.id)
                    .cloned()
                    .unwrap_or_else(|| thread.page()),
            })
            .collect();
        let mut repos: Vec<RepoState> = self
            .checked
            .iter()
            .filter_map(|(repo, checked)| {
                let default = self.info(repo).map_or("", |info| &info.default_branch);
                repo_state(repo, default, &checked.runs)
            })
            .collect();
        repos.sort_by_key(|repo| (repo.state != "failed", std::cmp::Reverse(repo.at)));
        self.view.repos = repos;
    }
}

fn as_told(repo: &str, run: &Run) -> Told {
    Told {
        repo: repo.to_owned(),
        workflow: run.workflow().to_owned(),
        branch: run.head_branch.clone().unwrap_or_default(),
        attempt: run.run_attempt,
        at: moment(&run.updated_at),
    }
}

/// What's new in a repository's runs: each failure once per attempt, unless
/// a later run passed already, and each branch that's green again.
fn run_news(repo: &str, runs: &[Run], memory: &mut Memory) -> Vec<News> {
    let mut news = Vec::new();
    let mut said = |kind, label: &str, run: &Run| {
        news.push(News {
            kind,
            repo: repo.to_owned(),
            title: format!("{} on {}", run.workflow(), run.branch(repo)),
            label: label.to_owned(),
            page: run.page(repo),
        });
    };
    let mut branches: BTreeMap<String, Vec<&Run>> = BTreeMap::new();
    for run in runs {
        let key = format!("{repo}|{}|{}", run.workflow_id, run.branch(repo));
        branches.entry(key).or_default().push(run);
    }
    for (key, mut runs) in branches {
        runs.sort_by_key(|run| std::cmp::Reverse(run.run_number));
        let last = runs.iter().find(|run| run.failed() || run.passed());
        let passed = runs
            .iter()
            .filter(|run| run.passed())
            .map(|run| run.run_number)
            .max()
            .unwrap_or(0);
        for run in runs.iter().filter(|run| run.failed()) {
            let told = as_told(repo, run);
            if memory.see_run(run.id, run.run_attempt, told.at)
                && !memory.was_told(&told)
                && run.run_number > passed
            {
                said(Kind::Ci, "CI failed", run);
            }
        }
        match last {
            Some(run) if run.failed() => memory.redden(
                key,
                Red {
                    repo: repo.to_owned(),
                    number: run.run_number,
                    at: moment(&run.updated_at),
                },
            ),
            Some(run) if memory.turns_green(&key, run.run_number) => {
                said(Kind::Green, "CI is green again", run);
            }
            _ => {}
        }
    }
    news
}

/// A repository's state: its default branch's, each workflow by its last
/// run, or the last run's when that branch has none. `None` without runs.
fn repo_state(repo: &str, default: &str, runs: &[Run]) -> Option<RepoState> {
    let mut latest: BTreeMap<u64, &Run> = BTreeMap::new();
    for run in runs {
        // A pull request from a fork's `main` isn't the default branch.
        if run.branch(repo) == default && run.event != "pull_request" {
            let last = latest.entry(run.workflow_id).or_insert(run);
            if run.run_number > last.run_number {
                *last = run;
            }
        }
    }
    let mut last: Vec<&Run> = latest.into_values().collect();
    if last.is_empty() {
        last.extend(runs.iter().max_by_key(|run| moment(&run.updated_at)));
    }
    let state = |run: &Run| {
        if run.running() {
            "running"
        } else if run.failed() {
            "failed"
        } else if run.passed() {
            "passed"
        } else {
            "none"
        }
    };
    let run = last.into_iter().min_by_key(|run| {
        let rank = ["failed", "running", "passed", "none"]
            .iter()
            .position(|name| *name == state(run));
        (rank, std::cmp::Reverse(moment(&run.updated_at)))
    })?;
    Some(RepoState {
        repo: repo.to_owned(),
        state: state(run),
        workflow: run.workflow().to_owned(),
        branch: run.branch(repo),
        at: moment(&run.updated_at),
        run: run.id,
        page: run.page(repo),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: u64, attempt: u64, conclusion: Option<&str>, minute: u32) -> Run {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": "CI", "head_branch": "main", "event": "push",
            "status": if conclusion.is_some() { "completed" } else { "in_progress" },
            "conclusion": conclusion, "workflow_id": 1, "run_number": id, "run_attempt": attempt,
            "updated_at": format!("2026-01-02T10:{minute:02}:00Z"),
            "head_repository": { "full_name": "octo/app" },
        }))
        .unwrap()
    }

    fn started() -> Memory {
        let mut memory = Memory::default();
        memory.start(moment("2026-01-02T10:00:00Z"));
        memory
    }

    fn said(memory: &mut Memory, runs: &[Run]) -> Vec<Kind> {
        let news = run_news("octo/app", runs, memory);
        news.into_iter().map(|news| news.kind).collect()
    }

    #[test]
    fn a_failure_is_said_once_per_attempt_then_green() {
        let mut memory = started();
        let passed = run(1, 1, Some("success"), 1);
        let failed = run(2, 1, Some("failure"), 2);
        assert_eq!(
            said(&mut memory, &[failed.clone(), passed.clone()]),
            [Kind::Ci]
        );
        assert_eq!(said(&mut memory, &[failed, passed.clone()]), []);
        // The re-run going on hides the failure: the older pass isn't green.
        assert_eq!(said(&mut memory, &[run(2, 2, None, 3), passed.clone()]), []);
        assert_eq!(
            said(
                &mut memory,
                &[run(2, 2, Some("timed_out"), 4), passed.clone()]
            ),
            [Kind::Ci]
        );
        assert_eq!(
            said(
                &mut memory,
                &[run(2, 3, Some("cancelled"), 5), passed.clone()]
            ),
            []
        );
        let green = [run(2, 4, Some("success"), 6), passed];
        assert_eq!(said(&mut memory, &green), [Kind::Green]);
        assert_eq!(said(&mut memory, &green), []);
    }

    #[test]
    fn a_failure_already_fixed_says_nothing() {
        let mut memory = started();
        let runs = [run(3, 1, Some("success"), 3), run(2, 1, Some("failure"), 2)];
        assert_eq!(said(&mut memory, &runs), []);
    }

    #[test]
    fn a_failure_the_notification_said_is_not_said_again() {
        let mut memory = started();
        let failed = run(2, 1, Some("failure"), 2);
        memory.tell(Told {
            at: moment(&failed.updated_at) + 60,
            ..as_told("octo/app", &failed)
        });
        assert_eq!(said(&mut memory, std::slice::from_ref(&failed)), []);
        assert_eq!(
            said(&mut memory, &[run(3, 1, Some("failure"), 3), failed]),
            [Kind::Ci]
        );
    }

    #[test]
    fn a_repository_is_as_its_default_branch() {
        let mut feature = run(9, 1, Some("failure"), 9);
        feature.head_branch = Some("feature".into());
        let mut lint = run(4, 1, Some("failure"), 1);
        lint.workflow_id = 2;
        let mut fork = run(8, 1, Some("failure"), 8);
        fork.head_repository = Some(model::Named {
            full_name: "mona/app".into(),
        });
        let passed = run(3, 1, Some("success"), 3);
        let state = |default: &str, runs: &[Run]| {
            repo_state("octo/app", default, runs).map(|state| (state.state, state.run))
        };
        assert_eq!(
            state("main", &[feature.clone(), fork, passed.clone()]),
            Some(("passed", 3))
        );
        // One workflow failing is enough.
        assert_eq!(state("main", &[passed.clone(), lint]), Some(("failed", 4)));
        assert_eq!(
            state("main", &[run(5, 1, None, 5), passed.clone()]),
            Some(("running", 5))
        );
        assert_eq!(state("trunk", &[feature, passed]), Some(("failed", 9)));
        assert_eq!(state("main", &[]), None);
    }
}
