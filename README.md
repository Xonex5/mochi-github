# GitHub for Mochi

The island says when a CI run fails, or when a pull request or an issue comes in, on your GitHub repositories. A plugin for [Mochi](https://github.com/DavidutzDev/mochi).

Created by [Xonex5](https://github.com/Xonex5).

## What it does

- A notice with the repository, the title and what happened. A click opens the page in the browser. Several new things at once make one notice with their count, and a click on that one opens the control center page.
- A bubble with the number of unread notifications, hidden when there are none. A red mark on it means the CI of a repository fails.
- A control center card with the unread count, the last two notifications and how the CI is.
- A control center page with every unread notification, to open or mark as read, and each repository's last CI state.

It reads GitHub through the `gh` CLI with the account signed in there, and never sees the token. It changes one thing on GitHub, and only when you click **Mark as read** or run `mochi ipc github read`: that notification becomes read. Opening a notification doesn't mark it.

## Needs

- Mochi 0.5.0 or newer. The last version for Mochi 0.4.8 is commit `2cefe82`.
- `gh`, signed in with `gh auth login`. A classic token needs the `repo` scope, which `gh auth login` asks for.
- `xdg-open`, from xdg-utils.
- `cargo`, to build it.

Without `gh`, or signed out, the card says how to fix it.

## Install

In `~/.config/mochi/plugins.toml`:

```toml
[plugins.github]
source = "git:github.com/Xonex5/mochi-github"
```

Add `"github"` to `modules` in `~/.config/mochi/config.toml`, then:

```sh
mochi plugins install github
```

## Where the news comes from

Pull requests, issues, reviews, mentions and releases come from GitHub's notifications, so what you hear about follows [your notification settings](https://github.com/settings/notifications) and the repositories you watch.

Failed runs come from two places:

- The notifications, when "Actions" is on for "On GitHub" in those settings. GitHub only sends them for runs you started, and for scheduled workflows you wrote. They have no link to the run, only a title like `CI workflow run failed for main branch`, so the plugin reads the repository's runs to find it.
- The last 20 runs of the repositories you own that were pushed last, whatever those settings say.

Each failed attempt is said once, even when both places report it. A failure that a later run already fixed is not said. When a branch whose run failed passes again, a notice says so.

Whatever was there before the first start makes no notice. What was said is kept in `$XDG_STATE_HOME/mochi/github.json`, the last 500 notifications and the last 500 failed runs, so a restart says nothing twice.

## How many requests

Two minutes between two readings of the notifications is 30 requests an hour. Every 5 minutes, one request lists your repositories and one goes to each of those checked, 10 at most: up to 132 an hour. The defaults cost at most 162 requests an hour, plus one or two for each new notification, out of GitHub's 5000. Most answers are "not modified", which GitHub doesn't count.

Fewer repositories are checked when little happens:

- One without workflow runs, or not pushed for a week, is checked once an hour, unless it's pushed or its CI fails.
- One not pushed for 60 days isn't checked, unless `repos` names it.

The plugin waits longer when GitHub asks for it, stops until the limit resets when fewer than 200 requests are left, and waits up to 15 minutes between tries after errors. Offline it stays quiet, and reads again once Mochi's network module says the network is back.

## Settings

In `~/.config/mochi/config.toml`, with their defaults:

```toml
[module.github]
notifications_minutes = 2     # minutes between two readings of the notifications
ci_minutes = 5                # minutes between two checks of the runs, 0 for never
max_repos = 10                # how many repositories to check for runs
repos = []                    # only these: "owner/name" or "owner/*"
ignore = []                   # never these
ignore_own = true             # no notice for your own comments, merges and so on
bubble = true
notice_seconds = 8
notice_ci = true              # a run failed
notice_green = true           # its branch is green again
notice_pull_requests = true
notice_issues = true
notice_reviews = true         # a review is asked from you
notice_mentions = true
notice_releases = false
notice_other = false          # discussions, commit comments, alerts, invitations
```

`repos` and `ignore` apply to the notifications, the count and the runs. `repos` can name repositories you don't own, to have their runs checked too. `ignore_own` never hides a failed run. `settings.toml` describes each setting.

## Actions

```sh
mochi ipc github status       # the unread notifications and the CI states, with their ids
mochi ipc github refresh      # read GitHub now; answers once it's published
mochi ipc github open <id>    # open one in the browser
mochi ipc github read <id>    # mark one as read on GitHub
```

GitHub asks for a minute between two readings of the notifications. `refresh` keeps to that, and says so when it's too early.

## Limits

- Only github.com, not GitHub Enterprise Server.
- The count and the page have the last 50 unread notifications; past that, the count shows a `+`.
- A notification doesn't say who caused it. The plugin looks at the comment, the merge or the opening from around the same time, so your own push or label change may still make a notice, if GitHub sends you one.
- A release opens on the repository's releases page, since GitHub's API gives no link to it in the notification. Its notice opens the release itself.

## Tests

`cargo test` runs the plugin against `tests/gh`, a stand-in for `gh` that answers from made-up files. No test talks to GitHub.
