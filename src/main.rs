//! GitHub on the island: a notice when a CI run fails or a pull request or
//! an issue comes in, a bubble with the unread count, a card and a page.
//!
//! Everything goes through `gh api`, which holds the account. `watch` reads
//! the notifications and the workflow runs and says what's new; this file
//! shows it and answers the actions. The one thing it changes on GitHub is
//! marking a notification as read, when the user asks for that one.

mod gh;
mod memory;
mod model;
mod watch;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use mochi_sdk::{
    ActivityId, ActivitySpec, Area, BubbleId, BubbleSpec, ModuleCommand, ModuleCtx, ModuleEvent,
    Priority, Value, json,
};
use serde::Deserialize;
use tokio::sync::{mpsc, watch as channel};
use tokio::time::MissedTickBehavior;

use gh::{Fault, Gh};
use model::Kind;
use watch::{Asks, News, Problem, Update, View, Watcher};

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    /// Minutes between two readings of the notifications.
    notifications_minutes: u64,
    /// Minutes between two checks of the workflow runs; 0 never.
    ci_minutes: u64,
    /// How many repositories to check for runs.
    max_repos: usize,
    /// Only these, as `owner/name` or `owner/*`; empty for all.
    repos: Vec<String>,
    /// Never these.
    ignore: Vec<String>,
    /// No notice for the user's own actions.
    ignore_own: bool,
    bubble: bool,
    notice_seconds: u64,
    notice_ci: bool,
    notice_green: bool,
    notice_pull_requests: bool,
    notice_issues: bool,
    notice_reviews: bool,
    notice_mentions: bool,
    notice_releases: bool,
    notice_other: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            notifications_minutes: 2,
            ci_minutes: 5,
            max_repos: 10,
            repos: Vec::new(),
            ignore: Vec::new(),
            ignore_own: true,
            bubble: true,
            notice_seconds: 8,
            notice_ci: true,
            notice_green: true,
            notice_pull_requests: true,
            notice_issues: true,
            notice_reviews: true,
            notice_mentions: true,
            notice_releases: false,
            notice_other: false,
        }
    }
}

impl Settings {
    /// Refuses what can't work, with the setting's name.
    fn check(&self) -> Result<(), String> {
        for (name, patterns) in [("repos", &self.repos), ("ignore", &self.ignore)] {
            for pattern in patterns {
                let plain = match pattern.strip_suffix("/*") {
                    Some(owner) => model::is_repo(&format!("{owner}/x")),
                    None => model::is_repo(pattern),
                };
                if !plain {
                    return Err(format!(
                        "{name} has \"{pattern}\": write \"owner/name\" or \"owner/*\""
                    ));
                }
            }
        }
        Ok(())
    }

    fn notifications_interval(&self) -> Duration {
        Duration::from_secs(self.notifications_minutes.clamp(1, 1440) * 60)
    }

    fn ci_interval(&self) -> Duration {
        Duration::from_secs(self.ci_minutes.clamp(1, 1440) * 60)
    }

    /// Whether this repository shows at all.
    fn allows(&self, repo: &str) -> bool {
        let any = |patterns: &[String]| patterns.iter().any(|one| model::matches(one, repo));
        (self.repos.is_empty() || any(&self.repos)) && !any(&self.ignore)
    }

    /// Whether this kind gets a notice.
    fn says(&self, kind: Kind) -> bool {
        match kind {
            Kind::Ci => self.notice_ci,
            Kind::Green => self.notice_green,
            Kind::Review => self.notice_reviews,
            Kind::Mention => self.notice_mentions,
            Kind::PullRequest => self.notice_pull_requests,
            Kind::Issue => self.notice_issues,
            Kind::Release => self.notice_releases,
            Kind::Other => self.notice_other,
        }
    }
}

/// The programs and files outside the plugin, so tests bring their own.
struct Outside {
    gh: Gh,
    /// Opens the address given after it.
    open: Vec<String>,
    memory: PathBuf,
    /// The least time between two checks of the runs, even when asked.
    gap: Duration,
    /// How often the texts like `5 min ago` are looked at again.
    tick: Duration,
}

impl Outside {
    fn real() -> Self {
        let words = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect();
        // In a scope of its own, a browser this starts outlives mochid. That
        // takes systemd's user manager.
        let manager = std::env::var_os("XDG_RUNTIME_DIR")
            .is_some_and(|dir| PathBuf::from(dir).join("systemd/private").exists());
        let open = if manager && installed("systemd-run") {
            words(&[
                "systemd-run",
                "--user",
                "--scope",
                "--slice=app.slice",
                "--quiet",
                "--",
                "xdg-open",
            ])
        } else {
            words(&["xdg-open"])
        };
        Self {
            gh: Gh {
                program: words(&["gh"]),
            },
            open,
            memory: memory::default_path(),
            gap: Duration::from_secs(60),
            tick: Duration::from_secs(60),
        }
    }
}

fn installed(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

fn main() -> std::process::ExitCode {
    mochi_sdk::run(|ctx| serve(ctx, Outside::real()))
}

/// What a task beside the main loop finished.
enum Done {
    /// A notification was marked as read, or not.
    Read {
        id: String,
        at: i64,
        command: ModuleCommand,
        result: Result<(), Fault>,
    },
    /// A page opened, or not; the command when one asked for it.
    Opened(Result<(), String>, Option<ModuleCommand>),
}

/// The longest title in a notice, about two lines of it, and in the card.
const NOTICE_TITLE: usize = 100;
const CARD_TITLE: usize = 38;

/// How long after marking a notification as read GitHub may still list it.
const SETTLED: Duration = Duration::from_secs(60);

struct Plugin {
    settings: Settings,
    gh: Gh,
    open: Vec<String>,
    done: mpsc::UnboundedSender<Done>,
    view: View,
    /// Marked as read here: when each last changed, and when it was marked.
    hidden: HashMap<String, (i64, tokio::time::Instant)>,
    /// Being marked as read now.
    marking: HashSet<String>,
    published: Value,
    bubble: Option<(BubbleId, Value)>,
    /// The notice on the island, and the news it says.
    notice: Option<ActivityId>,
    news: Vec<News>,
}

async fn serve(mut ctx: ModuleCtx, outside: Outside) -> Result<(), mochi_sdk::Error> {
    let settings: Settings = ctx.settings()?;
    settings.check()?;

    let (asks, asked) = channel::channel(Asks::default());
    let (updates, mut updated) = mpsc::unbounded_channel();
    let watcher = Watcher::new(
        outside.gh.clone(),
        settings.clone(),
        outside.memory,
        outside.gap,
    );
    tokio::spawn(watcher.run(updates, asked));

    let (done, mut finished) = mpsc::unbounded_channel();
    let mut plugin = Plugin {
        settings,
        gh: outside.gh,
        open: outside.open,
        done,
        view: View::default(),
        hidden: HashMap::new(),
        marking: HashSet::new(),
        published: Value::Null,
        bubble: None,
        notice: None,
        news: Vec::new(),
    };
    plugin.publish(&ctx);
    // `refresh` commands, each with the count that answers it.
    let mut waiting: Vec<(u64, ModuleCommand)> = Vec::new();
    let mut online = None;
    let mut tick = tokio::time::interval(outside.tick);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            event = ctx.next_event() => match event {
                // mochid closed the connection: time to go.
                None => return Ok(()),
                Some(ModuleEvent::Command(command)) if command.action == "refresh" => {
                    asks.send_modify(|asks| asks.refresh += 1);
                    waiting.push((asks.borrow().refresh, command));
                }
                Some(ModuleEvent::Command(command)) => plugin.command(command),
                Some(ModuleEvent::Clicked(activity)) if plugin.notice == Some(activity) => {
                    plugin.notice_clicked(&ctx);
                }
                Some(ModuleEvent::Ended { activity, .. }) if plugin.notice == Some(activity) => {
                    plugin.notice = None;
                    plugin.news.clear();
                }
                Some(ModuleEvent::BubbleClicked(_)) => open_page(&ctx),
                Some(ModuleEvent::State { module, state }) if module == "network" => {
                    let now = connected(&state);
                    if now == Some(true) && online == Some(false) {
                        asks.send_modify(|asks| asks.online += 1);
                    }
                    online = now.or(online);
                }
                Some(_) => {}
            },
            Some(update) = updated.recv() => {
                let Update { view, news, answers, answer } = update;
                plugin.view = view;
                plugin.publish(&ctx);
                plugin.say(&ctx, news);
                let (ready, rest) = waiting.drain(..).partition(|(asked, _)| *asked <= answers);
                waiting = rest;
                for (_, command) in ready {
                    match &answer {
                        Ok(Some(note)) => command.answer(Ok(note.clone())),
                        Ok(None) => command.reply(Ok(())),
                        Err(problem) => command.reply(Err(problem.clone())),
                    }
                }
            }
            Some(done) = finished.recv() => plugin.finished(&ctx, done),
            // Publishes only when a text changed.
            _ = tick.tick() => plugin.publish(&ctx),
        }
    }
}

/// Whether the network module's state says there's a network; `None` when
/// it says nothing.
fn connected(state: &Value) -> Option<bool> {
    let icon = state["status"]["icon"].as_str()?;
    Some(!matches!(icon, "offline" | "wifi-off"))
}

/// Opens the plugin's control center page.
fn open_page(ctx: &ModuleCtx) {
    let open = ctx.call("control-center", "open", &["github/github"]);
    tokio::spawn(async move {
        if let Err(error) = open.await {
            eprintln!("cannot open the control center: {error}");
        }
    });
}

impl Plugin {
    /// The unread notifications, without those just marked as read.
    fn unread(&self) -> impl Iterator<Item = &watch::Unread> {
        self.view.unread.iter().filter(|unread| {
            self.hidden
                .get(&unread.id)
                .is_none_or(|(at, _)| unread.at > *at)
        })
    }

    fn failing(&self) -> usize {
        let failed = |repo: &&watch::RepoState| repo.state == "failed";
        self.view.repos.iter().filter(failed).count()
    }

    fn state(&self) -> Value {
        let now = model::now();
        json!({
            "ready": self.view.ready,
            "problem": self.view.fault.map(|problem| json!({
                "text": problem.text(),
                "fix": problem.fix(),
                "icon": match problem {
                    Problem::Missing => "download",
                    Problem::SignedOut | Problem::NoNotifications => "login",
                    Problem::Limited => "schedule",
                    Problem::Offline | Problem::Server => "cloud_off",
                },
            })),
            "count": self.unread().count(),
            "more": self.view.more,
            "failing": self.failing(),
            "running": self.view.repos.iter().any(|repo| repo.state == "running"),
            // The card's.
            "last": self.unread().take(2).map(|unread| json!({
                "icon": unread.icon,
                "title": model::short(&unread.title, CARD_TITLE),
            })).collect::<Vec<_>>(),
            "unread": self.unread().map(|unread| json!({
                "id": unread.id,
                "repo": unread.repo,
                "title": unread.title,
                "label": unread.label,
                "icon": unread.icon,
                "at": unread.at,
                "when": model::ago(unread.at, now),
                "marking": self.marking.contains(&unread.id),
            })).collect::<Vec<_>>(),
            "repos": self.view.repos.iter().map(|repo| json!({
                "id": format!("run-{}", repo.run),
                "repo": repo.repo,
                "state": repo.state,
                "workflow": repo.workflow,
                "branch": repo.branch,
                "at": repo.at,
                "when": model::ago(repo.at, now),
            })).collect::<Vec<_>>(),
        })
    }

    /// Publishes the state and the bubble, when they changed.
    fn publish(&mut self, ctx: &ModuleCtx) {
        // One marked as read stays hidden until a later reading.
        let read_at = self.view.read_at;
        self.hidden
            .retain(|_, (_, marked)| read_at.is_none_or(|read| read < *marked + SETTLED));
        let state = self.state();
        if state == self.published {
            return;
        }
        let count = state["count"].as_u64().unwrap_or(0);
        let payload = json!({
            "count": count,
            "more": state["more"],
            "failing": state["failing"],
        });
        ctx.publish_state(state.clone());
        self.published = state;

        if !self.settings.bubble || count == 0 {
            if let Some((bubble, _)) = self.bubble.take() {
                ctx.hide_bubble(bubble);
            }
        } else if self
            .bubble
            .as_ref()
            .is_none_or(|(_, shown)| *shown != payload)
        {
            // More unread than before is news to a stack of bubbles.
            let news = self
                .bubble
                .as_ref()
                .is_some_and(|(_, shown)| shown["count"].as_u64().unwrap_or(0) < count);
            let mut spec = BubbleSpec::new("Bubble")
                .key("unread")
                .area(Area::Right)
                .tooltip(tooltip(&payload))
                .payload(payload.clone());
            if news {
                spec = spec.news();
            }
            self.bubble = Some((ctx.show_bubble(spec), payload));
        }
    }

    /// Says what's new in one notice, together with what the notice still on
    /// the island, or waiting for it, says.
    fn say(&mut self, ctx: &ModuleCtx, news: Vec<News>) {
        if news.is_empty() {
            return;
        }
        self.news.extend(news);
        let failed = self.news.iter().any(|news| news.kind == Kind::Ci);
        let payload = match self.news.as_slice() {
            [one] => json!({
                "icon": one.kind.icon(),
                "tone": match one.kind {
                    Kind::Ci => "danger",
                    Kind::Green => "success",
                    _ => "accent",
                },
                "label": one.label,
                "title": model::short(&one.title, NOTICE_TITLE),
                "repo": one.repo,
            }),
            several => json!({
                "icon": if failed { Kind::Ci.icon() } else { Kind::Other.icon() },
                "tone": if failed { "danger" } else { "accent" },
                "label": "GitHub",
                "title": summary(several),
                "repo": repositories(several),
            }),
        };
        let spec = ActivitySpec::new("Notice")
            .key("news")
            .payload(payload)
            .priority(if failed {
                Priority::HIGH
            } else {
                Priority::NORMAL
            })
            .timeout(Duration::from_secs(
                self.settings.notice_seconds.clamp(2, 60),
            ));
        self.notice = Some(ctx.present(spec));
    }

    /// One thing opens its page, several the control center's page.
    fn notice_clicked(&mut self, ctx: &ModuleCtx) {
        match self.news.as_slice() {
            [one] => self.browse(one.page.clone(), None),
            _ => open_page(ctx),
        }
        if let Some(notice) = self.notice.take() {
            ctx.withdraw(notice);
        }
        self.news.clear();
    }

    fn command(&mut self, command: ModuleCommand) {
        let id = command.args.str("id").unwrap_or_default().to_owned();
        match command.action.as_str() {
            "status" => {
                let status = self.status();
                command.answer(Ok(status));
            }
            "open" => match self.page(&id) {
                Some(page) => self.browse(page, Some(command)),
                None => command.reply(Err(unknown(&id))),
            },
            "read" => self.read(id, command),
            _ => command.reply(Err("no such action".into())),
        }
    }

    fn page(&self, id: &str) -> Option<String> {
        let run = |repo: &&watch::RepoState| {
            id.strip_prefix("run-").and_then(|run| run.parse().ok()) == Some(repo.run)
        };
        self.unread()
            .find(|unread| unread.id == id)
            .map(|unread| unread.page.clone())
            .or_else(|| {
                self.view
                    .repos
                    .iter()
                    .find(run)
                    .map(|repo| repo.page.clone())
            })
    }

    /// Marks one notification as read, one at a time each.
    fn read(&mut self, id: String, command: ModuleCommand) {
        let at = self
            .unread()
            .find(|unread| unread.id == id)
            .map(|one| one.at);
        let (Some(at), Ok(thread)) = (at, id.parse::<u64>()) else {
            return command.reply(Err(unknown(&id)));
        };
        if !self.marking.insert(id.clone()) {
            return command.reply(Err("It's being marked as read already.".into()));
        }
        let (gh, done) = (self.gh.clone(), self.done.clone());
        tokio::spawn(async move {
            let result = gh.mark_read(thread).await;
            let _ = done.send(Done::Read {
                id,
                at,
                command,
                result,
            });
        });
    }

    /// Opens a page in the browser, beside the main loop.
    fn browse(&self, page: String, command: Option<ModuleCommand>) {
        let (open, done) = (self.open.clone(), self.done.clone());
        tokio::spawn(async move {
            let _ = done.send(Done::Opened(browse(&open, &page).await, command));
        });
    }

    fn finished(&mut self, ctx: &ModuleCtx, done: Done) {
        let (result, command) = match done {
            Done::Read {
                id,
                at,
                command,
                result,
            } => {
                self.marking.remove(&id);
                if result.is_ok() {
                    self.hidden.insert(id, (at, tokio::time::Instant::now()));
                }
                self.publish(ctx);
                let result = result.map_err(|fault| {
                    let why = match fault {
                        Fault::Missing => Problem::Missing,
                        Fault::SignedOut => Problem::SignedOut,
                        Fault::Offline => Problem::Offline,
                        Fault::Limited(_) => Problem::Limited,
                        Fault::Denied => {
                            return "Not marked as read: GitHub refused it.".to_owned();
                        }
                        Fault::Server => Problem::Server,
                    };
                    format!("Not marked as read. {}.", why.text())
                });
                (result, Some(command))
            }
            Done::Opened(result, command) => (result, command),
        };
        // A click has nowhere else to show what went wrong.
        if let Err(problem) = &result {
            ctx.present(
                ActivitySpec::new("Notice")
                    .key("problem")
                    .payload(json!({
                        "icon": "error",
                        "tone": "danger",
                        "label": "GitHub",
                        "title": problem,
                        "repo": "",
                    }))
                    .timeout(Duration::from_secs(4)),
            );
        }
        if let Some(command) = command {
            command.reply(result);
        }
    }

    /// What `mochi ipc github status` prints.
    fn status(&self) -> String {
        let mut lines = Vec::new();
        if let Some(problem) = self.view.fault {
            lines.push(format!("{}. {}.", problem.text(), problem.fix()));
        } else if !self.view.ready {
            lines.push("reading GitHub for the first time".to_owned());
        }
        let count = self.unread().count();
        if self.view.ready || count > 0 {
            lines.push(format!(
                "{count}{} unread, {} failing",
                if self.view.more { "+" } else { "" },
                match self.failing() {
                    1 => "1 repository".to_owned(),
                    failing => format!("{failing} repositories"),
                }
            ));
        }
        for unread in self.unread() {
            lines.push(format!(
                "{}  {}: {} ({})",
                unread.id,
                unread.repo,
                plain(&unread.title),
                unread.label
            ));
        }
        for repo in &self.view.repos {
            lines.push(format!(
                "run-{}  {}: {}, {} on {}",
                repo.run,
                repo.repo,
                repo.state,
                plain(&repo.workflow),
                plain(&repo.branch)
            ));
        }
        lines.join("\n")
    }
}

fn unknown(id: &str) -> String {
    format!(
        "Nothing here has the id \"{}\": `mochi ipc github status` lists them.",
        plain(id)
    )
}

/// A title for a terminal: without control characters.
fn plain(text: &str) -> String {
    text.chars().filter(|char| !char.is_control()).collect()
}

/// What the pointer resting on the bubble shows, from the bubble's payload.
fn tooltip(payload: &Value) -> String {
    let more = if payload["more"] == true { "+" } else { "" };
    let unread = format!("{}{more} unread on GitHub", payload["count"]);
    match payload["failing"].as_u64() {
        None | Some(0) => unread,
        Some(1) => format!("{unread}, CI fails in 1 repository"),
        Some(failing) => format!("{unread}, CI fails in {failing} repositories"),
    }
}

/// `2 failed CI runs, 1 issue`.
fn summary(news: &[News]) -> String {
    let mut counts: std::collections::BTreeMap<Kind, usize> = std::collections::BTreeMap::new();
    for news in news {
        *counts.entry(news.kind).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(kind, count)| kind.counted(count))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `octo/app, octo/site and 2 more`.
fn repositories(news: &[News]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for news in news {
        if !names.contains(&news.repo.as_str()) {
            names.push(&news.repo);
        }
    }
    match names.len() {
        0..=2 => names.join(", "),
        count => format!("{} and {} more", names[..2].join(", "), count - 2),
    }
}

/// Runs the opener with `page` as one argument. An opener still running
/// after a few seconds is the browser itself: it stays.
async fn browse(open: &[String], page: &str) -> Result<(), String> {
    let failed = || "The browser couldn't be opened: check that xdg-open works.".to_owned();
    if !model::openable(page) {
        return Err("Only pages of github.com open from here.".to_owned());
    }
    let (program, before) = open.split_first().ok_or_else(failed)?;
    let mut child = tokio::process::Command::new(program)
        .args(before)
        .arg(page)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|_| failed())?;
    match tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
        Ok(Ok(status)) if !status.success() => Err(failed()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
