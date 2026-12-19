use std::io::Write as _;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use jiff::Timestamp;

use crate::github::Client;
use crate::inbox;
use crate::model::{DraftComment, PullRef, ReviewVerdict, Side};
use crate::session::{self, Loaded, TimelineItem};
use crate::store::Store;

#[derive(Parser, Debug)]
#[command(name = "ogre", about = "A code review tool", version)]
pub struct Cli {
    #[arg(value_name = "PULL", help = "owner/repo#123 or a pull request URL")]
    pub pull: Option<String>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    #[command(about = "List pull requests waiting on you")]
    List {
        #[arg(long, help = "Restrict to one repository (owner/repo)")]
        repo: Option<String>,
    },
    #[command(about = "Show a pull request, its threads and what changed since your last visit")]
    Show { pull: String },
    #[command(about = "Print the diff of a pull request")]
    Diff {
        pull: String,
        #[arg(long, help = "Regenerate the diff from full file contents")]
        full: bool,
    },
    #[command(about = "List changed files")]
    Files { pull: String },
    #[command(about = "Add a pending review comment")]
    Comment {
        pull: String,
        #[command(flatten)]
        at: CommentLocation,
        #[arg(short, long)]
        message: String,
    },
    #[command(about = "List pending review comments")]
    Drafts { pull: String },
    #[command(about = "Submit the pending review")]
    Submit {
        pull: String,
        #[arg(long, conflicts_with_all = ["comment", "request_changes"])]
        approve: bool,
        #[arg(long, conflicts_with = "request_changes")]
        comment: bool,
        #[arg(long)]
        request_changes: bool,
        #[arg(short, long, default_value = "")]
        message: String,
    },
    #[command(about = "Mark everything in a pull request as seen")]
    Seen { pull: String },
    #[command(about = "Show the config file location, or write a default one")]
    Config {
        #[arg(long, help = "Write a default config file if none exists")]
        init: bool,
    },
}

#[derive(Args, Debug)]
pub struct CommentLocation {
    #[arg(long)]
    pub path: String,
    #[arg(long)]
    pub line: u64,
    #[arg(long, help = "First line of a multi-line comment")]
    pub start: Option<u64>,
    #[arg(long, default_value = "right", value_parser = ["left", "right"])]
    pub side: String,
}

pub fn run(command: Command) -> Result<()> {
    if let Command::Config { init } = command {
        let path = crate::config::config_path();
        if init {
            let written = crate::config::write_default()?;
            println!("wrote {}", written.display());
        } else {
            println!(
                "{}{}",
                path.display(),
                if path.exists() {
                    ""
                } else {
                    " (not created yet; run `ogre config --init`)"
                }
            );
            println!("themes: {}", crate::config::themes_dir().display());
            if let Some(zed) = crate::zed::settings() {
                println!("zed: light={:?} dark={:?}", zed.light, zed.dark);
            }
        }
        return Ok(());
    }
    let client = Client::from_environment()?;
    let store = Store::open_default()?;
    let mut out = std::io::stdout().lock();
    match command {
        Command::List { repo } => {
            let sections = inbox::fetch(&client, &store, repo.as_deref())?;
            for section in sections {
                if section.pulls.is_empty() {
                    continue;
                }
                writeln!(out, "{}", section.title)?;
                for entry in &section.pulls {
                    let marker = if entry.unread { "*" } else { " " };
                    writeln!(
                        out,
                        "{marker} {:<32} {:<60} {} {}",
                        entry.pull.reference.to_string(),
                        truncate(&entry.pull.title, 60),
                        entry.pull.author,
                        relative(entry.pull.updated_at),
                    )?;
                }
                writeln!(out)?;
            }
        }
        Command::Show { pull } => {
            let loaded = session::load(&client, &store, &pull.parse()?, None)?;
            print_show(&mut out, &loaded)?;
        }
        Command::Diff { pull, full } => {
            let loaded = session::load(&client, &store, &pull.parse()?, None)?;
            let patch = if full {
                let mut sources = Vec::new();
                session::fetch_sources(
                    &client,
                    &loaded.pull.reference.repo_slug(),
                    &loaded.merge_base,
                    &loaded.pull.head_sha,
                    &loaded.files,
                    |s| sources.push(s),
                )?;
                session::full_patch(&loaded.files, &sources)
            } else {
                crate::diffgen::patch_from_github(&loaded.files)
            };
            out.write_all(patch.as_bytes())?;
        }
        Command::Files { pull } => {
            let loaded = session::load(&client, &store, &pull.parse()?, None)?;
            for file in &loaded.files {
                writeln!(
                    out,
                    "{:?}\t+{}\t-{}\t{}\t{:?}",
                    file.status,
                    file.additions,
                    file.deletions,
                    file.path,
                    loaded.file_viewed(file)
                )?;
            }
        }
        Command::Comment { pull, at, message } => {
            let reference: PullRef = pull.parse()?;
            let draft = DraftComment {
                id: 0,
                path: at.path,
                side: if at.side == "left" {
                    Side::Left
                } else {
                    Side::Right
                },
                start_line: at.start,
                line: at.line,
                body: message,
                reply_to: None,
                created_at: Timestamp::now(),
            };
            let id = store.insert_draft(&reference, &draft)?;
            writeln!(out, "added pending comment {id}")?;
        }
        Command::Drafts { pull } => {
            let reference: PullRef = pull.parse()?;
            for draft in store.drafts(&reference)? {
                writeln!(
                    out,
                    "[{}] {}:{}{} ({:?})\n    {}",
                    draft.id,
                    draft.path,
                    draft
                        .start_line
                        .map(|s| format!("{s}-"))
                        .unwrap_or_default(),
                    draft.line,
                    draft.side,
                    draft.body.replace('\n', "\n    ")
                )?;
            }
        }
        Command::Submit {
            pull,
            approve,
            comment,
            request_changes,
            message,
        } => {
            let verdict = if approve {
                ReviewVerdict::Approve
            } else if request_changes {
                ReviewVerdict::RequestChanges
            } else if comment {
                ReviewVerdict::Comment
            } else {
                bail!("pass one of --approve, --comment or --request-changes");
            };
            let reference: PullRef = pull.parse()?;
            let loaded = session::load(&client, &store, &reference, None)?;
            let drafts = store.drafts(&reference)?;
            if drafts.is_empty() && message.trim().is_empty() && verdict != ReviewVerdict::Approve {
                bail!("nothing to submit: no pending comments and no message");
            }
            let id = client.submit_review(
                &reference,
                &loaded.pull.head_sha,
                verdict,
                &message,
                &drafts,
            )?;
            store.clear_drafts(&reference)?;
            writeln!(out, "submitted review {id} with {} comments", drafts.len())?;
        }
        Command::Seen { pull } => {
            let reference: PullRef = pull.parse()?;
            let loaded = session::load(&client, &store, &reference, None)?;
            store.mark_all_seen(&reference, &loaded.pull.head_sha)?;
            writeln!(out, "marked {reference} as seen")?;
        }
        Command::Config { .. } => unreachable!(),
    }
    Ok(())
}

fn print_show(out: &mut impl std::io::Write, loaded: &Loaded) -> Result<()> {
    let pull = &loaded.pull;
    writeln!(out, "{} {}", pull.reference, pull.title)?;
    writeln!(
        out,
        "{} wants to merge {} into {} · {:?}{} · {:?}",
        pull.author,
        pull.head_ref,
        pull.base_ref,
        pull.state,
        if pull.draft { " (draft)" } else { "" },
        pull.review_decision
    )?;
    writeln!(
        out,
        "{} files, +{} −{}, {} commits, {} threads ({} unresolved)",
        loaded.files.len(),
        pull.additions,
        pull.deletions,
        pull.commits.len(),
        pull.threads.len(),
        pull.threads.iter().filter(|t| !t.resolved).count()
    )?;
    let new = loaded.whats_new();
    match new.since {
        Some(since) if !new.is_empty() => writeln!(
            out,
            "\nSince your last visit ({}): {}",
            relative(since),
            new.summary()
        )?,
        Some(since) => writeln!(
            out,
            "\nNothing new since your last visit ({})",
            relative(since)
        )?,
        None => writeln!(out, "\nFirst visit")?,
    }
    if !loaded.drafts.is_empty() {
        writeln!(
            out,
            "{} pending comment(s) in your draft review",
            loaded.drafts.len()
        )?;
    }
    writeln!(out, "\nTimeline")?;
    let mut divider_printed = false;
    for item in session::timeline(pull) {
        if !divider_printed && loaded.is_new(item.at()) {
            writeln!(out, "  ───── new since your last visit ─────")?;
            divider_printed = true;
        }
        let when = relative(item.at());
        match item {
            TimelineItem::Commit(c) => writeln!(
                out,
                "  {when:>8}  commit   {} {} ({})",
                c.short_sha(),
                c.headline,
                c.author
            )?,
            TimelineItem::ForcePush(f) => writeln!(
                out,
                "  {when:>8}  force-push by {} {}…→{}…",
                f.actor,
                &f.before[..7.min(f.before.len())],
                &f.after[..7.min(f.after.len())]
            )?,
            TimelineItem::Review(r) => writeln!(
                out,
                "  {when:>8}  review   {} {:?}{}",
                r.author,
                r.state,
                if r.body.is_empty() {
                    String::new()
                } else {
                    format!(": {}", first_line(&r.body))
                }
            )?,
            TimelineItem::Comment(c) => writeln!(
                out,
                "  {when:>8}  comment  {}: {}",
                c.author,
                first_line(&c.body)
            )?,
            TimelineItem::ThreadComment { thread, comment } => writeln!(
                out,
                "  {when:>8}  {}  {}:{} {}: {}",
                if thread.resolved {
                    "resolved"
                } else {
                    "thread  "
                },
                thread.path,
                thread
                    .line
                    .map(|l| l.to_string())
                    .unwrap_or_else(|| "outdated".into()),
                comment.author,
                first_line(&comment.body)
            )?,
        }
    }
    Ok(())
}

fn first_line(text: &str) -> String {
    truncate(text.lines().next().unwrap_or(""), 90)
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn relative(at: Timestamp) -> String {
    let seconds = Timestamp::now().duration_since(at).as_secs();
    let (value, unit) = if seconds < 60 {
        return "now".into();
    } else if seconds < 3600 {
        (seconds / 60, "m")
    } else if seconds < 86_400 {
        (seconds / 3600, "h")
    } else if seconds < 86_400 * 30 {
        (seconds / 86_400, "d")
    } else if seconds < 86_400 * 365 {
        (seconds / (86_400 * 30), "mo")
    } else {
        (seconds / (86_400 * 365), "y")
    };
    format!("{value}{unit}")
}
