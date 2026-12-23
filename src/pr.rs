//! `kelp pr`: the review threads of a GitHub pull request that are not
//! resolved become notes, so the next prompt gives them to the agent like
//! notes typed in the window. Reads GitHub through the `gh` command.
//!
//! On a public repository anyone can comment, and a note is a request that an
//! agent acts on. So only comments by the user, by people who belong to the
//! repository and by the names in config.toml are read, unless asked for all.
use crate::notes::{Note, Store};
use anyhow::{bail, Context, Result};
use serde_json::Value;

const USAGE: &str = "usage: kelp pr [number] [--all]
  number   default: the pull request of the current branch
  --all    also comments by people who are not the repository's owner, members or collaborators";

/// Most review threads read from one pull request.
const THREADS: usize = 100;

const QUERY: &str = "query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      headRefName
      reviewThreads(first: 100) {
        nodes {
          isResolved path line originalLine diffSide
          comments(first: 50) { nodes { url body authorAssociation viewerDidAuthor author { login } } }
        }
      }
    }
  }
}";

fn gh(args: &[&str]) -> Result<String> {
    let out = std::process::Command::new("gh").args(args).output().map_err(|_| anyhow::anyhow!("kelp pr reads GitHub through the gh command, which is not installed: https://cli.github.com"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{}", err.lines().find(|l| !l.trim().is_empty()).unwrap_or("gh failed").trim().trim_end_matches('.'));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Whether an agent may act on comment `c`.
fn trusted(c: &Value, names: &[String]) -> bool {
    let login = c["author"]["login"].as_str().unwrap_or("");
    c["viewerDidAuthor"].as_bool() == Some(true)
        || matches!(c["authorAssociation"].as_str(), Some("OWNER" | "MEMBER" | "COLLABORATOR"))
        || (!login.is_empty() && names.iter().any(|n| n.trim_start_matches('@').trim_end_matches("[bot]").eq_ignore_ascii_case(login)))
}

#[derive(Default, Debug, PartialEq)]
struct LeftOut {
    /// threads that are resolved
    resolved: usize,
    /// comments by people outside the repository, and who they are
    comments: usize,
    writers: Vec<String>,
}

/// The notes for the threads in GitHub's answer that are not resolved, with
/// the comments that `keep` lets through, and what is left out.
fn notes_from(answer: &Value, keep: impl Fn(&Value) -> bool) -> (Vec<Note>, LeftOut) {
    let mut left = LeftOut::default();
    let mut out = vec![];
    let threads = answer["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"].as_array().cloned().unwrap_or_default();
    for t in threads {
        if t["isResolved"].as_bool() == Some(true) {
            left.resolved += 1;
            continue;
        }
        let comments = t["comments"]["nodes"].as_array().cloned().unwrap_or_default();
        let (Some(file), Some(first)) = (t["path"].as_str(), comments.first()) else { continue };
        // one note holds the whole thread, each comment after its writer's name
        let (kept, dropped): (Vec<&Value>, Vec<&Value>) = comments.iter().partition(|c| keep(c));
        left.comments += dropped.len();
        for c in dropped {
            let who = c["author"]["login"].as_str().unwrap_or("someone").to_string();
            if !left.writers.contains(&who) {
                left.writers.push(who);
            }
        }
        if kept.is_empty() {
            continue;
        }
        let body: Vec<String> = kept.iter().map(|c| format!("{}: {}", c["author"]["login"].as_str().unwrap_or("someone"), c["body"].as_str().unwrap_or("").trim())).collect();
        // a comment on a whole file has no line; one on code that changed since has only its first line
        let line = t["line"].as_u64().or(t["originalLine"].as_u64()).unwrap_or(1) as u32;
        let side = if t["diffSide"].as_str() == Some("LEFT") { "old" } else { "new" };
        out.push(Note {
            id: String::new(),
            file: file.into(),
            side: side.into(),
            line,
            body: body.join("\n").chars().take(4000).collect(),
            // as the user's own notes, so the prompt hook passes them on and the stop hook waits for a reply
            author: "user".into(),
            parent: None,
            anchor: vec![],
            stale: false,
            source: first["url"].as_str().map(String::from),
            heard: 0,
        });
    }
    (out, left)
}

pub fn run(args: &[String]) -> Result<()> {
    let all = args.iter().any(|a| a == "--all");
    let args: Vec<&String> = args.iter().filter(|a| *a != "--all").collect();
    let number: u64 = match args.as_slice() {
        [] => gh(&["pr", "view", "--json", "number", "-q", ".number"])?.parse().context("gh pr view gave no number")?,
        [n] => n.trim_start_matches('#').parse().map_err(|_| anyhow::anyhow!("{USAGE}"))?,
        _ => bail!("{USAGE}"),
    };
    let mut store = Store::open(std::path::Path::new("."))?;
    let answer = gh(&["api", "graphql", "-F", "owner={owner}", "-F", "repo={repo}", "-F", &format!("number={number}"), "-f", &format!("query={QUERY}")])?;
    let answer: Value = serde_json::from_str(&answer).context("reading GitHub's answer")?;
    let pr = &answer["data"]["repository"]["pullRequest"];
    if pr.is_null() {
        bail!("No pull request {number} in this repository");
    }
    let names = &crate::config::get().pr.trusted;
    let (mut notes, left) = notes_from(&answer, |c| all || trusted(c, names));
    let total = pr["reviewThreads"]["nodes"].as_array().map_or(0, Vec::len);
    // a file that is not here has no line to put a note on; a line past the end goes on the last one
    let root = store.root().to_path_buf();
    let before = notes.len();
    notes.retain_mut(|n| {
        let Some(text) = crate::notes::read(&root.join(&n.file)) else { return n.side == "old" };
        n.line = n.line.clamp(1, text.lines().count().max(1) as u32);
        true
    });
    let missing = before - notes.len();
    let open = notes.len();
    let (added, changed) = store.import(notes)?;
    let plural = |n: usize, word: &str| if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") };
    let mut said = if open + missing == 0 {
        format!("Pull request {number} has no open review threads{}", if left.comments > 0 { " by people of this repository" } else { "" })
    } else {
        format!("{} from pull request {number}", if added == 0 { "No new notes".into() } else { format!("Added {}", plural(added, "note")) })
    };
    for (n, what) in [(changed, "changed on GitHub"), (open - added - changed, "already here"), (missing, "on a file that is not here"), (left.resolved, "resolved and left out")] {
        if n > 0 {
            said += &format!(", {n} {what}");
        }
    }
    if total == THREADS {
        said += &format!(" (only the first {THREADS} threads were read)");
    }
    if left.comments > 0 {
        let more = if left.writers.len() > 3 { format!(" and {} more", left.writers.len() - 3) } else { String::new() };
        let who = left.writers[..left.writers.len().min(3)].join(", ");
        said += &format!(". Left out {} by people outside the repository ({who}{more}): an agent would act on them. Read them on GitHub, then add them with: kelp pr {number} --all", plural(left.comments, "comment"));
    }
    let here = crate::git::git(&["branch", "--show-current"]).unwrap_or_default();
    if let Some(head) = pr["headRefName"].as_str().filter(|h| *h != here.trim() && open > 0) {
        said += &format!(". It is on branch {head} and you are on {}, so lines may not match", here.trim());
    }
    println!("{said}");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn open_threads_become_notes_and_resolved_ones_are_counted() {
        let thread = |resolved: bool, line: &str, side: &str, comments: &str| format!(r#"{{"isResolved":{resolved},"path":"src/a.rs","line":{line},"originalLine":7,"diffSide":"{side}","comments":{{"nodes":[{comments}]}}}}"#);
        let comment = |who: &str, body: &str| format!(r#"{{"url":"https://example.test/{who}","body":"{body}","author":{{"login":"{who}"}}}}"#);
        let nodes = [
            thread(false, "12", "RIGHT", &format!("{},{}", comment("ada", "rename this"), comment("bo", " agreed "))),
            thread(true, "3", "RIGHT", &comment("ada", "done")),
            // code that changed since the comment: GitHub keeps only the line it was on
            thread(false, "null", "LEFT", &comment("bo", "why removed?")),
        ]
        .join(",");
        let answer = serde_json::from_str(&format!(r#"{{"data":{{"repository":{{"pullRequest":{{"headRefName":"x","reviewThreads":{{"nodes":[{nodes}]}}}}}}}}}}"#)).unwrap();
        let (notes, left) = super::notes_from(&answer, |_| true);
        assert_eq!(left, super::LeftOut { resolved: 1, ..Default::default() });
        let got: Vec<(&str, u32, &str, &str)> = notes.iter().map(|n| (n.side.as_str(), n.line, n.body.as_str(), n.source.as_deref().unwrap())).collect();
        assert_eq!(got, [("new", 12, "ada: rename this\nbo: agreed", "https://example.test/ada"), ("old", 7, "bo: why removed?", "https://example.test/bo")]);
        assert!(notes.iter().all(|n| n.is_user() && n.file == "src/a.rs"));
        // a thread keeps the comments of the people let through, and goes when there are none
        let (notes, left) = super::notes_from(&answer, |c| c["author"]["login"] == "ada");
        assert_eq!((notes.len(), notes[0].body.as_str()), (1, "ada: rename this"));
        assert_eq!((left.comments, left.writers), (2, vec!["bo".to_string()]));
    }

    #[test]
    fn only_people_of_the_repository_are_trusted() {
        let by = |login: &str, association: &str, own: bool| serde_json::json!({ "author": { "login": login }, "authorAssociation": association, "viewerDidAuthor": own });
        let names = ["@Review-Bot[bot]".to_string()];
        let ok = |c| super::trusted(&c, &names);
        assert!(ok(by("a", "OWNER", false)) && ok(by("a", "MEMBER", false)) && ok(by("a", "COLLABORATOR", false)));
        assert!(!ok(by("a", "CONTRIBUTOR", false)) && !ok(by("a", "NONE", false)) && !ok(by("a", "FIRST_TIMER", false)));
        assert!(ok(by("me", "NONE", true)) && ok(by("review-bot", "NONE", false)));
        // a deleted account, and an answer without the fields
        assert!(!ok(serde_json::json!({ "author": null })) && !super::trusted(&serde_json::json!({}), &["".into()]));
    }
}
