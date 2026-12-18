//! `kelp pr`: the review threads of a GitHub pull request that are not
//! resolved become notes, so the next prompt gives them to the agent like
//! notes typed in the window. Reads GitHub through the `gh` command.
use crate::notes::{Note, Store};
use anyhow::{bail, Context, Result};
use serde_json::Value;

const USAGE: &str = "usage: kelp pr [number]   (default: the pull request of the current branch)";

/// Most review threads read from one pull request.
const THREADS: usize = 100;

const QUERY: &str = "query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      headRefName
      reviewThreads(first: 100) {
        nodes {
          isResolved path line originalLine diffSide
          comments(first: 50) { nodes { url body author { login } } }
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

/// The notes for the threads in GitHub's answer that are not resolved, and how many are resolved.
fn notes_from(answer: &Value) -> (Vec<Note>, usize) {
    let mut resolved = 0;
    let mut out = vec![];
    let threads = answer["data"]["repository"]["pullRequest"]["reviewThreads"]["nodes"].as_array().cloned().unwrap_or_default();
    for t in threads {
        if t["isResolved"].as_bool() == Some(true) {
            resolved += 1;
            continue;
        }
        let comments = t["comments"]["nodes"].as_array().cloned().unwrap_or_default();
        let (Some(file), Some(first)) = (t["path"].as_str(), comments.first()) else { continue };
        // one note holds the whole thread, each comment after its writer's name
        let body: Vec<String> = comments.iter().map(|c| format!("{}: {}", c["author"]["login"].as_str().unwrap_or("someone"), c["body"].as_str().unwrap_or("").trim())).collect();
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
        });
    }
    (out, resolved)
}

pub fn run(args: &[String]) -> Result<()> {
    let number: u64 = match args {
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
    let (mut notes, resolved) = notes_from(&answer);
    let total = notes.len() + resolved;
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
        format!("Pull request {number} has no open review threads")
    } else {
        format!("{} from pull request {number}", if added == 0 { "No new notes".into() } else { format!("Added {}", plural(added, "note")) })
    };
    for (n, what) in [(changed, "got new replies"), (open - added - changed, "already here"), (missing, "on a file that is not here"), (resolved, "resolved and left out")] {
        if n > 0 {
            said += &format!(", {n} {what}");
        }
    }
    if total == THREADS {
        said += &format!(" (only the first {THREADS} threads were read)");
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
        let (notes, resolved) = super::notes_from(&answer);
        assert_eq!(resolved, 1);
        let got: Vec<(&str, u32, &str, &str)> = notes.iter().map(|n| (n.side.as_str(), n.line, n.body.as_str(), n.source.as_deref().unwrap())).collect();
        assert_eq!(got, [("new", 12, "ada: rename this\nbo: agreed", "https://example.test/ada"), ("old", 7, "bo: why removed?", "https://example.test/bo")]);
        assert!(notes.iter().all(|n| n.is_user() && n.file == "src/a.rs"));
    }
}
