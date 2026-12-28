use std::io::Write;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use jiff::Timestamp;

use crate::format::{relative, short_sha, truncate};
use crate::github::Client;
use crate::inbox;
use crate::model::{
    Commit, CommitRange, DraftComment, Note, NoteLocation, Priority, PullRef, ReviewVerdict, Side,
};
use crate::session::{self, Loaded, TimelineItem, Visiting};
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
    #[command(
        about = "Add a private note, or delete one",
        long_about = "Add a private note to a pull request, or delete one.\n\nNotes stay on this machine and are never sent to GitHub. A note is on lines of a file, given by --path and --line."
    )]
    Note {
        pull: String,
        #[command(flatten)]
        at: NoteAt,
        #[arg(short, long, required_unless_present = "delete")]
        message: Option<String>,
        #[arg(long, help = "Mark the note as written by an agent rather than by you")]
        by_agent: bool,
        #[arg(
            long,
            value_name = "P1|P2|P3",
            help = "How much the note matters: P1 the most, P3 the least"
        )]
        priority: Option<Priority>,
        #[arg(
            long,
            value_name = "ID",
            help = "Delete the note with this id instead of adding one",
            conflicts_with_all = ["message", "by_agent", "priority", "path"]
        )]
        delete: Option<i64>,
    },
    #[command(about = "List private notes")]
    Notes { pull: String },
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
    #[arg(
        long,
        help = "Comment on one commit's diff rather than the whole pull request's (a SHA or the start of one)"
    )]
    pub commit: Option<String>,
}

/// Where a private note goes: on lines of a file, given the way a comment's
/// are. Only deleting a note takes neither.
#[derive(Args, Debug)]
pub struct NoteAt {
    #[arg(long, requires = "line", required_unless_present = "delete")]
    pub path: Option<String>,
    #[arg(long, requires = "path", required_unless_present = "delete")]
    pub line: Option<u64>,
    #[arg(long, requires = "line", help = "First line of a multi-line note")]
    pub start: Option<u64>,
    #[arg(long, default_value = "right", value_parser = ["left", "right"])]
    pub side: String,
    #[arg(
        long,
        requires = "line",
        help = "Note on one commit's diff rather than the whole pull request's (a SHA or the start of one)"
    )]
    pub commit: Option<String>,
}

pub fn run(command: Command) -> Result<()> {
    if let Command::Config { init } = command {
        return config(init);
    }
    let client = Client::from_environment()?;
    let store = Store::open_default()?;
    let mut out = std::io::stdout().lock();
    match command {
        Command::List { repo } => list(&mut out, &client, &store, repo.as_deref()),
        Command::Show { pull } => {
            let loaded = session::load(&client, &store, &pull.parse()?, Visiting::Peek)?;
            print_show(&mut out, &loaded)
        }
        Command::Diff { pull, full } => {
            let loaded = session::load(&client, &store, &pull.parse()?, Visiting::Peek)?;
            diff(&mut out, &client, &loaded, full)
        }
        Command::Files { pull } => {
            let loaded = session::load(&client, &store, &pull.parse()?, Visiting::Peek)?;
            print_files(&mut out, &loaded)
        }
        Command::Comment { pull, at, message } => {
            let reference = pull.parse()?;
            let on = match &at.commit {
                Some(sha) => {
                    let loaded = session::load(&client, &store, &reference, Visiting::Peek)?;
                    Some(commit_range(&loaded.pull.commits, sha)?)
                }
                None => None,
            };
            let id = store.insert_draft(&reference, &at.draft(message, on))?;
            Ok(writeln!(out, "added pending comment {id}")?)
        }
        Command::Drafts { pull } => print_drafts(&mut out, &store.drafts(&pull.parse()?)?),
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
            submit(&mut out, &client, &store, &pull.parse()?, verdict, &message)
        }
        Command::Note {
            pull,
            delete: Some(id),
            ..
        } => {
            let reference: PullRef = pull.parse()?;
            if !store.delete_note(&reference, id)? {
                bail!("{reference} has no note {id}");
            }
            Ok(writeln!(out, "deleted note {id}")?)
        }
        Command::Note {
            pull,
            at,
            message,
            by_agent,
            priority,
            delete: None,
        } => {
            let reference = pull.parse()?;
            let body = message.unwrap_or_default();
            if body.trim().is_empty() {
                bail!("the note is empty");
            }
            let on = match &at.commit {
                Some(sha) => {
                    let loaded = session::load(&client, &store, &reference, Visiting::Peek)?;
                    Some(commit_range(&loaded.pull.commits, sha)?)
                }
                None => None,
            };
            let id = store.insert_note(&reference, &at.note(body, by_agent, priority, on)?)?;
            Ok(writeln!(out, "added private note {id}")?)
        }
        Command::Notes { pull } => print_notes(&mut out, &store.notes(&pull.parse()?)?),
        Command::Seen { pull } => {
            let reference: PullRef = pull.parse()?;
            let loaded = session::load(&client, &store, &reference, Visiting::Peek)?;
            store.mark_all_seen(&reference, &loaded.pull.head_sha)?;
            Ok(writeln!(out, "marked {reference} as seen")?)
        }
        Command::Config { .. } => unreachable!("handled above, before authenticating"),
    }
}

/// Needs neither a token nor the store, so that it works before either is
/// set up.
fn config(init: bool) -> Result<()> {
    let path = crate::config::config_path();
    if init {
        let written = crate::config::write_default()?;
        println!("wrote {}", written.display());
        return Ok(());
    }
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
    Ok(())
}

fn list(out: &mut impl Write, client: &Client, store: &Store, repo: Option<&str>) -> Result<()> {
    for section in inbox::fetch(client, store, repo)? {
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
    Ok(())
}

fn diff(out: &mut impl Write, client: &Client, loaded: &Loaded, full: bool) -> Result<()> {
    let patch = if full {
        let sources = session::fetch_sources(
            client,
            &loaded.pull.reference.repo_slug(),
            &loaded.merge_base,
            &loaded.pull.head_sha,
            &loaded.files,
        )?;
        session::full_patch(&loaded.files, &sources)
    } else {
        crate::diffgen::patch_from_github(&loaded.files)
    };
    out.write_all(patch.as_bytes())?;
    Ok(())
}

fn print_files(out: &mut impl Write, loaded: &Loaded) -> Result<()> {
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
    Ok(())
}

fn print_drafts(out: &mut impl Write, drafts: &[DraftComment]) -> Result<()> {
    for draft in drafts {
        writeln!(
            out,
            "[{}] {}:{}{} ({:?}{})\n    {}",
            draft.id,
            draft.path,
            draft
                .start_line
                .map(|s| format!("{s}-"))
                .unwrap_or_default(),
            draft.line,
            draft.side,
            draft
                .on
                .as_ref()
                .map(|on| format!(" of {}", short_sha(&on.to)))
                .unwrap_or_default(),
            draft.body.replace('\n', "\n    ")
        )?;
    }
    Ok(())
}

fn print_notes(out: &mut impl Write, notes: &[Note]) -> Result<()> {
    for note in notes {
        let at = &note.at;
        let location = format!(
            "{}:{}{} ({:?}{})",
            at.path,
            at.start_line.map(|s| format!("{s}-")).unwrap_or_default(),
            at.line,
            at.side,
            at.on
                .as_ref()
                .map(|on| format!(" of {}", short_sha(&on.to)))
                .unwrap_or_default(),
        );
        writeln!(
            out,
            "[{}] {}{location} by {}, {}\n    {}",
            note.id,
            note.priority
                .map(|p| format!("{} ", p.name()))
                .unwrap_or_default(),
            note.author(),
            match relative(note.created_at).as_str() {
                "now" => "just now".to_string(),
                ago => format!("{ago} ago"),
            },
            note.body.replace('\n', "\n    ")
        )?;
    }
    Ok(())
}

fn submit(
    out: &mut impl Write,
    client: &Client,
    store: &Store,
    reference: &PullRef,
    verdict: ReviewVerdict,
    message: &str,
) -> Result<()> {
    let loaded = session::load(client, store, reference, Visiting::Peek)?;
    let drafts = store.drafts(reference)?;
    if drafts.is_empty() && message.trim().is_empty() && verdict != ReviewVerdict::Approve {
        bail!("nothing to submit: no pending comments and no message");
    }
    let id = session::submit_review(client, store, &loaded, verdict, message, &drafts)?;
    writeln!(out, "submitted review {id} with {} comments", drafts.len())?;
    Ok(())
}

impl CommentLocation {
    fn draft(self, body: String, on: Option<CommitRange>) -> DraftComment {
        DraftComment {
            id: 0,
            path: self.path,
            side: if self.side == "left" {
                Side::Left
            } else {
                Side::Right
            },
            start_line: self.start,
            line: self.line,
            body,
            reply_to: None,
            created_at: Timestamp::now(),
            on,
        }
    }
}

impl NoteAt {
    fn note(
        self,
        body: String,
        by_agent: bool,
        priority: Option<Priority>,
        on: Option<CommitRange>,
    ) -> Result<Note> {
        let side = if self.side == "left" {
            Side::Left
        } else {
            Side::Right
        };
        let (Some(path), Some(line)) = (self.path, self.line) else {
            bail!("a note needs --path and --line");
        };
        Ok(Note {
            id: 0,
            at: NoteLocation {
                path,
                side,
                start_line: self.start,
                line,
                on,
            },
            body,
            by_agent,
            priority,
            created_at: Timestamp::now(),
        })
    }
}

/// The diff of the one commit whose SHA starts with `sha`.
fn commit_range(commits: &[Commit], sha: &str) -> Result<CommitRange> {
    let mut matching = commits.iter().filter(|commit| commit.sha.starts_with(sha));
    let (Some(commit), None) = (matching.next(), matching.next()) else {
        bail!("{sha:?} doesn't name exactly one commit of the pull request");
    };
    let Some(parent) = &commit.parent else {
        bail!("commit {sha} has no parent to compare with");
    };
    Ok(CommitRange {
        from: parent.clone(),
        to: commit.sha.clone(),
    })
}

fn print_show(out: &mut impl Write, loaded: &Loaded) -> Result<()> {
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
    if !loaded.notes.is_empty() {
        writeln!(
            out,
            "{} private note(s), listed by `ogre notes`",
            loaded.notes.len()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ReviewState;
    use crate::testing::{
        comment, commit, force_push, loaded, pull_request, review, thread, visit,
    };

    #[test]
    fn long_text_is_truncated_with_an_ellipsis() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("exactly10!", 10), "exactly10!");
        assert_eq!(truncate("more than ten", 10), "more than…");
        assert_eq!(truncate("héllo wörld", 6), "héllo…");
        assert_eq!(first_line("one\ntwo"), "one");
        assert_eq!(first_line(""), "");
    }

    #[test]
    fn arguments_parse() {
        let cli = Cli::try_parse_from(["ogre", "o/r#1"]).unwrap();
        assert_eq!(cli.pull.as_deref(), Some("o/r#1"));
        assert!(cli.command.is_none());

        let cli = Cli::try_parse_from([
            "ogre", "comment", "o/r#1", "--path", "a.rs", "--line", "9", "--start", "7", "-m", "hi",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Comment { pull, at, message }) => {
                assert_eq!((pull.as_str(), message.as_str()), ("o/r#1", "hi"));
                assert_eq!((at.path.as_str(), at.line, at.start), ("a.rs", 9, Some(7)));
                assert_eq!(at.side, "right");
            }
            other => panic!("unexpected {other:?}"),
        }

        assert!(
            Cli::try_parse_from([
                "ogre", "comment", "o/r#1", "--path", "a", "--line", "1", "--side", "up", "-m", "x"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from(["ogre", "submit", "o/r#1", "--approve", "--request-changes"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["ogre", "submit", "o/r#1", "--comment", "--request-changes"])
                .is_err()
        );
        assert!(Cli::try_parse_from(["ogre", "submit", "o/r#1", "--approve"]).is_ok());
    }

    fn shown(loaded: &Loaded) -> String {
        let mut out = Vec::new();
        print_show(&mut out, loaded).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn show_prints_a_first_visit() {
        let mut pull = pull_request();
        pull.draft = true;
        pull.commits = vec![commit("0123456789", None, 10)];
        let text = shown(&loaded(pull, visit(None, None)));
        assert!(text.starts_with("o/r#1 A pull request\n"));
        assert!(text.contains("author wants to merge feature into main · Open (draft) · None"));
        assert!(text.contains("0 files, +0 −0, 1 commits, 0 threads (0 unresolved)"));
        assert!(text.contains("\nFirst visit\n"));
        assert!(text.contains("commit   01234567 commit 0123456789 (author)"));
        assert!(!text.contains("new since your last visit"));
    }

    #[test]
    fn show_marks_where_new_activity_starts() {
        let mut pull = pull_request();
        pull.commits = vec![commit("aaaaaaaa", None, 10)];
        pull.force_pushes = vec![force_push("1111111111", "2222222222", 200)];
        pull.comments = vec![comment("other", 300)];
        let mut resolved = thread("src/lib.rs", Some(4), vec![comment("other", 400)]);
        resolved.resolved = true;
        pull.threads = vec![
            resolved,
            thread("src/old.rs", None, vec![comment("other", 500)]),
        ];
        pull.reviews = vec![review(
            "other",
            ReviewState::Approved,
            "ship it\nmore",
            Some(600),
        )];
        let mut loaded = loaded(pull, visit(Some(100), Some("head")));
        loaded.drafts = vec![DraftComment {
            id: 1,
            path: "a.rs".into(),
            side: Side::Right,
            start_line: None,
            line: 1,
            body: "x".into(),
            reply_to: None,
            created_at: Timestamp::now(),
            on: None,
        }];
        let text = shown(&loaded);
        assert!(text.contains("Since your last visit ("));
        assert!(text.contains("1 force-push, 1 new review, 3 new comments"));
        assert!(text.contains("1 pending comment(s) in your draft review"));
        assert!(text.contains("2 threads (1 unresolved)"));
        let lines: Vec<&str> = text.lines().collect();
        let divider = lines
            .iter()
            .position(|l| l.contains("new since your last visit"))
            .unwrap();
        assert!(lines[divider - 1].contains("commit   aaaaaaaa"));
        assert!(lines[divider + 1].contains("force-push by author 1111111…→2222222…"));
        assert!(lines[divider + 2].contains("comment  other: comment by other"));
        assert!(lines[divider + 3].contains("resolved  src/lib.rs:4 other:"));
        assert!(lines[divider + 4].contains("thread    src/old.rs:outdated other:"));
        assert!(lines[divider + 5].contains("review   other Approved: ship it"));
        assert_eq!(text.matches("new since your last visit").count(), 1);
    }

    #[test]
    fn show_says_when_nothing_is_new() {
        let text = shown(&loaded(pull_request(), visit(Some(100), Some("head"))));
        assert!(text.contains("Nothing new since your last visit ("));
    }

    #[test]
    fn files_are_listed_with_their_view_state() {
        let mut loaded = loaded(pull_request(), visit(None, None));
        let mut seen = crate::testing::file("src/a.rs", crate::model::FileStatus::Modified);
        seen.additions = 3;
        seen.deletions = 1;
        let added = crate::testing::file("src/b.rs", crate::model::FileStatus::Added);
        loaded.viewed = vec![crate::store::ViewedFile {
            path: seen.path.clone(),
            blob_sha: seen.blob_sha.clone(),
        }];
        loaded.files = vec![seen, added];
        let mut out = Vec::new();
        print_files(&mut out, &loaded).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Modified\t+3\t-1\tsrc/a.rs\tViewed\nAdded\t+0\t-0\tsrc/b.rs\tUnviewed\n"
        );
    }

    #[test]
    fn comment_locations_become_drafts() {
        let location = |side: &str, start| CommentLocation {
            path: "a.rs".into(),
            line: 9,
            start,
            side: side.into(),
            commit: None,
        };
        let draft = location("left", Some(7)).draft("hi".into(), None);
        assert_eq!(
            (draft.side, draft.start_line, draft.line),
            (Side::Left, Some(7), 9)
        );
        assert_eq!((draft.body.as_str(), draft.reply_to), ("hi", None));
        assert_eq!(
            location("right", None).draft("x".into(), None).side,
            Side::Right
        );

        let mut out = Vec::new();
        let mut multiline = location("right", Some(7)).draft("one\ntwo".into(), None);
        multiline.id = 4;
        let on = commit_range(&[commit("abcdef0123", Some("parent"), 1)], "abc").unwrap();
        let mut single = location("left", None).draft("three".into(), Some(on));
        single.id = 5;
        print_drafts(&mut out, &[multiline, single]).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "[4] a.rs:7-9 (Right)\n    one\n    two\n[5] a.rs:9 (Left of abcdef0)\n    three\n"
        );
    }

    #[test]
    fn note_arguments_parse() {
        let parse =
            |args: &[&str]| Cli::try_parse_from([&["ogre", "note", "o/r#1"], args].concat());
        match parse(&[
            "-m",
            "hi",
            "--path",
            "a.rs",
            "--line",
            "3",
            "--by-agent",
            "--priority",
            "p2",
        ])
        .unwrap()
        .command
        {
            Some(Command::Note {
                at,
                message,
                by_agent,
                priority,
                delete,
                ..
            }) => {
                assert_eq!(
                    (message.as_deref(), by_agent, priority, delete),
                    (Some("hi"), true, Some(Priority::P2), None)
                );
                let at = at.note("hi".into(), true, priority, None).unwrap().at;
                assert_eq!((at.path.as_str(), at.line), ("a.rs", 3));
            }
            other => panic!("unexpected {other:?}"),
        }
        match parse(&["--delete", "4"]).unwrap().command {
            Some(Command::Note { delete, .. }) => assert_eq!(delete, Some(4)),
            other => panic!("unexpected {other:?}"),
        }
        assert!(parse(&["-m", "x", "--path", "a.rs", "--line", "3", "--start", "1"]).is_ok());
        for args in [
            &[][..],
            &["-m", "x"],
            &["-m", "x", "--path", "a.rs"],
            &["-m", "x", "--line", "3"],
            &["-m", "x", "--commit", "abc"],
            &["-m", "x", "--delete", "4"],
            &["--delete", "4", "--by-agent"],
            &["--delete", "4", "--priority", "P1"],
            &["-m", "x", "--priority", "P4"],
            &["-m", "x", "--priority", "high"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn notes_are_listed_with_where_and_who() {
        let at = |path: &str, side: &str, start| NoteAt {
            path: Some(path.to_string()),
            line: Some(9),
            start,
            side: side.into(),
            commit: None,
        };
        let on = commit_range(&[commit("abcdef0123", Some("parent"), 1)], "abc").unwrap();
        let mut mine = at("a.rs", "left", Some(7))
            .note("one\ntwo".into(), false, None, Some(on))
            .unwrap();
        mine.id = 1;
        let location = &mine.at;
        assert_eq!(
            (location.side, location.start_line, location.line),
            (Side::Left, Some(7), 9)
        );
        let mut agents = at("b.rs", "right", None)
            .note("three".into(), true, Some(Priority::P1), None)
            .unwrap();
        agents.id = 2;
        let mut out = Vec::new();
        print_notes(&mut out, &[mine, agents]).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "[1] a.rs:7-9 (Left of abcdef0) by you, just now\n    one\n    two\n[2] P1 b.rs:9 (Right) by agent, just now\n    three\n"
        );
    }

    #[test]
    fn a_commit_is_named_by_the_start_of_its_sha() {
        let commits = [
            commit("abc1", None, 1),
            commit("abd2", Some("abc1"), 2),
            commit("abd3", Some("abd2"), 3),
        ];
        let range = commit_range(&commits, "abd3").unwrap();
        assert_eq!((range.from.as_str(), range.to.as_str()), ("abd2", "abd3"));
        // Ambiguous, unknown, and a root commit with nothing to compare with.
        for sha in ["abd", "ffff", "abc1"] {
            assert!(commit_range(&commits, sha).is_err(), "{sha}");
        }
    }
}
