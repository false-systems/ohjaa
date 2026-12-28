//! `ohjaa apply` and `ohjaa apply --undo`.
//!
//! `apply` changes these things outside the home, and only those: a marked
//! block in git's global excludes file, and the knowledge block in each
//! agent's own global instruction file that exists
//! ([`crate::instructions`]). Each is recorded in `applied.toml` before it
//! is made (whether a file, a blank line or a final newline was there), so
//! `--undo` puts back exactly what was there, even after an apply that
//! failed midway. What it changed is then one commit in the home's history
//! ([`home::commit`]); a failed commit is said, and the change stands.
//!
//! An earlier apply also wrote a line into `~/.zshrc` that ran `ohjaa
//! shell-init zsh`, which ohjaa no longer has. Apply takes that line out
//! ([`zshrc_step`]), and `--undo` still takes it back as that apply
//! recorded it.
//!
//! Every change is planned before any is made, and `--dry-run` prints the
//! same plan.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::flat_toml;
use crate::gitconfig;
use crate::home;

/// The terminal's line an earlier apply wrote for the ohjaa at `ohjaa`.
fn launch_line(ohjaa: &Path) -> String {
    let quoted = home::quote_path(ohjaa);
    format!("[[ -x {quoted} ]] && eval \"$({quoted} shell-init zsh)\"")
}

/// The ohjaa a terminal's line an earlier apply wrote runs; `None` for any
/// other line.
pub fn launch_target(line: &str) -> Option<PathBuf> {
    let line = line.trim();
    let (path, _) = line.strip_prefix("[[ -x '")?.split_once("' ]] && eval ")?;
    let path = PathBuf::from(path.replace("'\\''", "'"));
    (launch_line(&path) == line).then_some(path)
}

pub const IGNORE_BEGIN: &str =
    "# >>> ohjaa apply: workflow files no repository tracks (edits inside are replaced)";
const IGNORE_END: &str = "# <<< ohjaa apply";
/// What every repository ignores without being told: the workflow's own files.
/// `.sykli/` holds sykli's receipts. `.ohjaa/` is where an earlier ohjaa kept
/// accepted lessons in a checkout; untracked, they would count in sykli's
/// tree digest, and no receipt would match a commit.
pub const IGNORED: &[&str] = &[".sykli/", ".ohjaa/"];

const RECORD_SCHEMA: &str = "ohjaa-applied.v2";
const LEGACY_RECORD_SCHEMA: &str = "ohjaa-applied.v1";

pub fn record_path(home: &Path) -> PathBuf {
    home.join("applied.toml")
}

/// What `apply` changed outside the home, key by key.
type Record = BTreeMap<String, String>;

fn read_record(home: &Path) -> Result<Record> {
    read_record_version(home).map(|(record, _)| record)
}

/// The record and whether it is a legacy v1 one, which holds no block
/// hashes: undo then verifies what it can — the markers and flags alone —
/// and says so (WP-09).
fn read_record_version(home: &Path) -> Result<(Record, bool)> {
    let path = record_path(home);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Record::new(), false))
        }
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    let mut tables =
        flat_toml::parse(&text).map_err(|why| anyhow::anyhow!("{}: {why}", path.display()))?;
    let mut record = tables.remove("").unwrap_or_default();
    let schema = record.remove("schema");
    match schema.as_deref() {
        None | Some(RECORD_SCHEMA) => Ok((record, false)),
        Some(LEGACY_RECORD_SCHEMA) => Ok((record, true)),
        Some(other) => Err(anyhow::anyhow!(
            "{}: unknown record schema {other:?}; fix it by hand or remove it",
            path.display()
        )),
    }
}

/// Refresh the recorded block hash for `file` after ohjaa itself rewrote
/// the block (a decision, a brief): the tripwire catches person edits, not
/// ohjaa's own writes, so an automatic rewrite must not leave the recorded
/// hash stale and make undo refuse a legitimate block (WP-09 review). No
/// recorded slot names the file: nothing to refresh.
pub(crate) fn refresh_block_hash(file: &Path) -> Result<()> {
    let home = std::path::absolute(home::ohjaa_home()?)?;
    let (mut record, legacy) = read_record_version(&home)?;
    let slot = record.iter().find_map(|(key, value)| {
        (key.starts_with("instructions_")
            && !key.ends_with("_blank")
            && !key.ends_with("_newline")
            && !key.ends_with("_hash")
            && home::same_path(Path::new(value), file))
        .then(|| key.clone())
    });
    let Some(slot) = slot else {
        return Ok(());
    };
    let now = read_or_empty(file)?;
    let Some(range) = crate::knowledge::block_range(&now)? else {
        return Ok(());
    };
    record.insert(format!("{slot}_hash"), block_hash(now[range].as_bytes()));
    write_record(&home, &record, legacy)
}

/// A stable 64-bit FNV-1a hash, spelled out in full so it is stable across
/// versions and platforms. It is an edit tripwire kept in the person's own
/// home, not a security boundary (WP-09): the managed block as apply wrote
/// it is hashed at apply and verified at undo, so an edit inside the block
/// is refused rather than destroyed.
fn block_hash(bytes: &[u8]) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("fnv1a64:{hash:016x}")
}

/// The ignore block's bytes as `text` holds them, for hashing: from the
/// begin line to the end line. Read the same way at apply and at undo, so
/// the hash compares like with like.
fn ignore_block_bytes(text: &str) -> Result<Option<String>, String> {
    let lines: Vec<&str> = text.lines().collect();
    Ok(find_block(&lines)?.map(|(begin, end)| {
        let mut bytes = String::new();
        for line in &lines[begin..=end] {
            bytes.push_str(line);
            bytes.push('\n');
        }
        bytes
    }))
}

fn write_record(home: &Path, record: &Record, legacy: bool) -> Result<()> {
    // The schema passes through: a legacy record stays labeled legacy until
    // every recorded block carries a hash, so no block is ever stripped
    // under a v2 label that implies a verification it did not get (WP-09
    // review). A new record is v2.
    let schema = if legacy {
        LEGACY_RECORD_SCHEMA
    } else {
        RECORD_SCHEMA
    };
    let mut text = format!(
        "# What `ohjaa apply` changed outside the home, so that `ohjaa apply --undo`\n\
         # puts back exactly what was there. Written by apply; removed by --undo.\n\
         schema = {}\n",
        flat_toml::quote(schema)
    );
    for (key, value) in record {
        text.push_str(&format!("{key} = {}\n", flat_toml::quote(value)));
    }
    home::write_file(&record_path(home), &text, None)
}

fn flag(value: bool) -> String {
    value.to_string()
}

fn ignore_block() -> Vec<String> {
    let mut block = vec![IGNORE_BEGIN.to_owned()];
    block.extend(IGNORED.iter().map(|line| (*line).to_owned()));
    block.push(IGNORE_END.to_owned());
    block
}

/// Where the managed block is: its first and last line.
fn find_block(lines: &[&str]) -> Result<Option<(usize, usize)>, String> {
    let Some(begin) = lines
        .iter()
        .position(|line| line.trim_end().starts_with("# >>> ohjaa apply"))
    else {
        return Ok(None);
    };
    let end = lines[begin..]
        .iter()
        .position(|line| line.trim_end() == IGNORE_END)
        .map(|offset| begin + offset)
        .ok_or_else(|| {
            format!(
                "line {}: an ohjaa block that never closes with {IGNORE_END:?}; fix it by hand",
                begin + 1
            )
        })?;
    Ok(Some((begin, end)))
}

fn joined(lines: Vec<String>) -> String {
    if lines.is_empty() {
        String::new()
    } else {
        lines.join("\n") + "\n"
    }
}

/// `current` with the managed block holding exactly [`IGNORED`]: replaced
/// where it is, else appended (after a blank line, the bool, when the file
/// does not end in one). An opened block that never closes is an error,
/// since replacing it could take lines the person wrote.
pub fn ignore_with_block(current: &str) -> Result<(String, bool), String> {
    let lines: Vec<&str> = current.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut blank = false;
    match find_block(&lines)? {
        Some((begin, end)) => {
            out.extend(lines[..begin].iter().map(|l| (*l).to_owned()));
            out.extend(ignore_block());
            out.extend(lines[end + 1..].iter().map(|l| (*l).to_owned()));
        }
        None => {
            out.extend(lines.iter().map(|l| (*l).to_owned()));
            if out.last().is_some_and(|line| !line.trim().is_empty()) {
                out.push(String::new());
                blank = true;
            }
            out.extend(ignore_block());
        }
    }
    Ok((joined(out), blank))
}

/// `current` without the managed block, and without the blank line apply
/// put before it. `None` when there is no block.
fn ignore_without_block(current: &str, blank_added: bool) -> Result<Option<String>, String> {
    let lines: Vec<&str> = current.lines().collect();
    let Some((mut begin, end)) = find_block(&lines)? else {
        return Ok(None);
    };
    if blank_added && begin > 0 && lines[begin - 1].trim().is_empty() {
        begin -= 1;
    }
    let mut out: Vec<String> = lines[..begin].iter().map(|l| (*l).to_owned()).collect();
    out.extend(lines[end + 1..].iter().map(|l| (*l).to_owned()));
    Ok(Some(joined(out)))
}

/// A change to `~/.zshrc`: the new text and what it removes and adds.
#[derive(Debug, PartialEq)]
struct ZshrcPlan {
    contents: String,
    removed: Vec<String>,
    added: Vec<String>,
}

/// A comment that names ohjaa: above apply's line, it is apply's own.
fn ohjaa_comment(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with('#') && line.to_lowercase().contains("ohjaa")
}

/// `current` with the terminal's line an earlier apply wrote (and apply's
/// comment above it) taken out, and `replaced`, the lines it once replaced,
/// put back in its place; else, with `blank`, the blank line apply put
/// before it taken out too. `None` when no such line is there.
fn zshrc_without_launcher(current: &str, replaced: &[String], blank: bool) -> Option<ZshrcPlan> {
    let lines: Vec<&str> = current.lines().collect();
    let at = lines
        .iter()
        .position(|line| launch_target(line).is_some())?;
    let mut begin = at;
    if begin > 0 && ohjaa_comment(lines[begin - 1]) {
        begin -= 1;
    }
    let removed: Vec<String> = lines[begin..=at].iter().map(|l| (*l).to_owned()).collect();
    if replaced.is_empty() && blank && begin > 0 && lines[begin - 1].trim().is_empty() {
        begin -= 1;
    }
    let mut out: Vec<String> = lines[..begin].iter().map(|l| (*l).to_owned()).collect();
    out.extend(replaced.iter().cloned());
    out.extend(lines[at + 1..].iter().map(|l| (*l).to_owned()));
    Some(ZshrcPlan {
        contents: joined(out),
        removed,
        added: replaced.to_vec(),
    })
}

/// Whether `key` of the record is about `~/.zshrc`.
fn zshrc_key(key: &str) -> bool {
    key == "zshrc" || key.starts_with("zshrc_")
}

/// The step that takes the terminal's line an earlier apply wrote out of
/// `~/.zshrc` (the one the record names, else zsh's own), with its comment.
/// That line runs `ohjaa shell-init`, which this ohjaa no longer has, so
/// every new terminal would say so. For `--undo` (`put_back`), the lines it
/// replaced when it was written go back in its place, as the record keeps
/// them. For apply they stay out, since they were an earlier ohjaa launcher,
/// and the record forgets the line once it is out: there is nothing left in
/// `~/.zshrc` to undo. `None` when no such line is there.
fn zshrc_step(home: &Path, record: &Record, put_back: bool) -> Result<Option<Step>> {
    let yes = |key: &str| record.get(key).is_some_and(|value| value == "true");
    let zshrc = record
        .get("zshrc")
        .map(PathBuf::from)
        .map_or_else(home::zshrc, Ok)?;
    let replaced: Vec<String> = record
        .get("zshrc_replaced")
        .filter(|_| put_back)
        .filter(|text| !text.is_empty())
        .map(|text| text.lines().map(str::to_owned).collect())
        .unwrap_or_default();
    let mut text = read_or_empty(&zshrc)?;
    let mut removed = Vec::new();
    let mut added = Vec::new();
    // Apply takes out every such line, and the blank line it put before its
    // own, once. Undo takes back the one it recorded, once: what it puts back
    // in its place may itself be an earlier ohjaa's line, and stays.
    let mut blank = yes("zshrc_blank");
    while let Some(plan) = zshrc_without_launcher(&text, &replaced, blank) {
        text = plan.contents;
        removed.extend(plan.removed);
        added.extend(plan.added);
        blank = false;
        if put_back {
            break;
        }
    }
    if removed.is_empty() {
        return Ok(None);
    }
    if put_back && record.is_empty() {
        eprintln!(
            "ohjaa apply --undo: no record of what the terminal's line replaced ({} is \
             missing); nothing is put back in its place",
            record_path(home).display()
        );
    }
    let newline = record
        .get("zshrc_newline")
        .is_none_or(|value| value == "true");
    let contents = as_it_was(text, newline);
    let remove_empty = yes("zshrc_created");
    let mut lines = String::new();
    for line in &removed {
        lines.push_str(&format!("\n  - {line}"));
    }
    for line in &added {
        lines.push_str(&format!("\n  + {line}"));
    }
    let target = zshrc.clone();
    Ok(Some(if put_back {
        step(
            ("change", "changed"),
            format!("{}:{lines}", zshrc.display()),
            Vec::new(),
            move || write_or_remove(&target, &contents, remove_empty),
        )
    } else {
        let home = home.to_path_buf();
        step(
            ("take", "took"),
            format!(
                "the terminal's line out of {}, an earlier apply's: it runs `ohjaa shell-init`, \
                 which this ohjaa does not have:{lines}",
                zshrc.display()
            ),
            Vec::new(),
            move || {
                write_or_remove(&target, &contents, remove_empty)?;
                let (mut record, legacy) = read_record_version(&home)?;
                record.retain(|key, _| !zshrc_key(key));
                write_record(&home, &record, legacy)
            },
        )
    }))
}

pub fn read_or_empty(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// The outermost folder above `file` that is not there, which writing it
/// makes (with every folder below it); `None` when its folder is there.
fn outermost_missing(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .take_while(|folder| !folder.as_os_str().is_empty() && !folder.exists())
        .last()
        .map(Path::to_path_buf)
}

/// The folders above `file`, up to `made` (one apply made), each taken out
/// once it is empty: a folder that holds anything else stays, and so does
/// every folder above it.
fn remove_made_folders(file: &Path, made: &Path) {
    for folder in file.ancestors().skip(1) {
        if !folder.starts_with(made) || std::fs::remove_dir(folder).is_err() {
            break;
        }
    }
}

/// Write `contents`, or remove the file when it is empty and `remove_empty`.
fn write_or_remove(path: &Path, contents: &str, remove_empty: bool) -> Result<()> {
    if remove_empty && contents.is_empty() {
        return home::remove_file(path);
    }
    home::write_file(path, contents, None)
}

fn remove_if_present(path: &Path) -> Result<()> {
    home::remove_file(path)
}

/// A planned change: what it is (as "would …" and as done), what to record
/// once it is made, and the making.
struct Step {
    will: String,
    did: String,
    record: Vec<(String, String)>,
    run: Box<dyn FnOnce() -> Result<()>>,
}

fn step(
    verb: (&str, &str),
    what: String,
    record: Vec<(String, String)>,
    run: impl FnOnce() -> Result<()> + 'static,
) -> Step {
    Step {
        will: format!("would {} {what}", verb.0),
        did: format!("{} {what}", verb.1),
        record,
        run: Box::new(run),
    }
}

/// The record entries a step makes, kept before the step runs, so an apply
/// that fails midway can still be undone. The first value of an undo key is
/// the one undo needs: placement flags stay first-wins, because undo
/// restores what the FIRST apply added around the block — updating them on
/// an in-place re-apply would leave that addition behind (pinned by the
/// apply-re-apply-undo tests). A block hash, though, must track the latest
/// write: knowledge re-applied changed the block, and a first-wins hash
/// would refuse every later undo (WP-09).
fn keep_record(home: &Path, entries: &[(String, String)]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let (mut record, legacy) = read_record_version(home)?;
    for (key, value) in entries {
        if key.ends_with("_hash") {
            record.insert(key.clone(), value.clone());
        } else {
            record.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    write_record(home, &record, legacy)
}

/// Whether text that is not empty ends without a newline (undo keeps it so).
fn lacks_final_newline(text: &str) -> bool {
    !text.is_empty() && !text.ends_with('\n')
}

pub fn apply(dry_run: bool) -> Result<i32> {
    let home = std::path::absolute(home::ohjaa_home()?)?;
    // What apply plans, makes and commits is one change to the home, never
    // interleaved with a decision's. A dry run writes nothing, the lock's
    // file included.
    let lock = (!dry_run).then(|| home::lock(&home)).transpose()?;
    let global = gitconfig::GlobalFacts::read()?;
    let mut steps: Vec<Step> = Vec::new();

    let ignore = global.excludes_file()?;
    let ignore_now = read_or_empty(&ignore)?;
    let (ignore_new, blank) = ignore_with_block(&ignore_now)
        .map_err(|why| anyhow::anyhow!("{}: {why}", ignore.display()))?;
    if ignore_new != ignore_now {
        let mut record = vec![
            (
                "ignore_file".to_owned(),
                ignore.to_string_lossy().into_owned(),
            ),
            ("ignore_created".to_owned(), flag(!ignore.exists())),
            ("ignore_blank".to_owned(), flag(blank)),
            (
                "ignore_newline".to_owned(),
                flag(!lacks_final_newline(&ignore_now)),
            ),
        ];
        // The folder writing the file makes, when its own is not there:
        // undo takes it out again, once nothing else is in it.
        if let Some(made) = outermost_missing(&ignore) {
            record.push((
                "ignore_folder".to_owned(),
                made.to_string_lossy().into_owned(),
            ));
        }
        // The block as written, hashed: undo verifies it before stripping
        // (WP-09).
        if let Some(bytes) = ignore_block_bytes(&ignore_new).ok().flatten() {
            record.push(("ignore_hash".to_owned(), block_hash(bytes.as_bytes())));
        }
        let target = ignore.clone();
        steps.push(step(
            ("add", "added"),
            format!(
                "{} to {} (git's global excludes), in a block marked \"ohjaa apply\"",
                IGNORED.join(" "),
                ignore.display()
            ),
            record,
            move || home::write_file(&target, &ignore_new, None),
        ));
    }

    let record = read_record(&home)?;
    steps.extend(zshrc_step(&home, &record, false)?);

    // Each agent's file apply could not write: the rest is applied, but
    // apply is not done while one stays unwritten, and every run says so.
    let (instruction, not_written, unreviewed) = instruction_steps(&record)?;
    steps.extend(instruction);
    // A node file the home's history does not hold as it is: the block
    // holds what the history holds, and apply is not done while it stays.
    for line in &unreviewed {
        println!("ohjaa apply: not delivered: {line}");
    }
    let except = (!not_written.is_empty()).then(|| {
        format!(
            "applied, except {} agent file{} not written: {}",
            not_written.len(),
            if not_written.len() == 1 { "" } else { "s" },
            not_written.join("; ")
        )
    });
    let code = if except.is_some() || !unreviewed.is_empty() {
        crate::INCOMPLETE
    } else {
        0
    };
    let undelivered = (!unreviewed.is_empty()).then(|| {
        format!(
            "not done: {} knowledge file{} not delivered, named above",
            unreviewed.len(),
            if unreviewed.len() == 1 { "" } else { "s" }
        )
    });

    if steps.is_empty() {
        match (&except, &undelivered) {
            (None, None) => println!(
                "ohjaa apply: nothing to change; the workflow is applied from {}",
                home.display()
            ),
            (Some(except), _) => println!("ohjaa apply: nothing else to change; {except}"),
            (None, Some(undelivered)) => {
                println!("ohjaa apply: nothing else to change; {undelivered}")
            }
        }
        return Ok(code);
    }
    if dry_run {
        for step in &steps {
            println!("ohjaa apply: {}", step.will);
        }
        println!("ohjaa apply: dry run; nothing was changed");
        if let Some(except) = &except {
            println!("ohjaa apply: it would be {except}");
        }
        return Ok(code);
    }
    let mut done = Vec::new();
    for step in steps {
        // Recorded before it is made: a failure after it can still be undone.
        keep_record(&home, &step.record)?;
        (step.run)()?;
        println!("ohjaa apply: {}", step.did);
        done.push(step.did);
    }
    let mut message = history_message("apply", &done);
    if let Some(except) = &except {
        let (subject, body) = message.split_once('\n').unwrap_or((&message, ""));
        message = format!(
            "{subject}; {} agent file{} not written\n{body}\n{}",
            not_written.len(),
            if not_written.len() == 1 { "" } else { "s" },
            not_written
                .iter()
                .map(|file| format!("not written: {file}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        home::commit_and_say(
            &home,
            &message,
            "ohjaa apply",
            lock.as_ref(),
            &[record_path(&home)],
        );
        println!("ohjaa apply: {except}");
    } else {
        home::commit_and_say(
            &home,
            &message,
            "ohjaa apply",
            lock.as_ref(),
            &[record_path(&home)],
        );
    }
    Ok(code)
}

/// The commit that records what apply (or `--undo`) did, change by change.
fn history_message(what: &str, done: &[String]) -> String {
    format!(
        "{what}: {} change{}\n\n{}",
        done.len(),
        if done.len() == 1 { "" } else { "s" },
        done.join("\n")
    )
}

/// The record's slots for the agent `key`'s files, in the order they were
/// recorded: `instructions_<key>` for the first file apply wrote a block
/// into, then `instructions_<key>_2`, `_3`, … for each other one (the agent's
/// folder moved by its variable between applies). Each slot keeps its own
/// `_blank` and `_newline`.
fn instruction_slots(record: &Record, key: &str) -> Vec<(String, PathBuf)> {
    let first = format!("instructions_{key}");
    let mut slots: Vec<(u32, String, PathBuf)> = record
        .iter()
        .filter_map(|(slot, file)| {
            let n = if *slot == first {
                1
            } else {
                let n = slot.strip_prefix(&first)?.strip_prefix('_')?;
                if !n.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                n.parse().ok()?
            };
            Some((n, slot.clone(), PathBuf::from(file)))
        })
        .collect();
    slots.sort();
    slots
        .into_iter()
        .map(|(_, slot, file)| (slot, file))
        .collect()
}

/// The slot that records `file` for the agent `key`: the one that already
/// names it, by whatever name (a link to its folder, or the folder a
/// variable names: [`home::same_path`]), else the next free one.
fn instruction_slot(record: &Record, key: &str, file: &Path) -> String {
    let slots = instruction_slots(record, key);
    if let Some((slot, _)) = slots
        .iter()
        .find(|(_, recorded)| home::same_path(recorded, file))
    {
        return slot.clone();
    }
    let first = format!("instructions_{key}");
    (1..)
        .map(|n| {
            if n == 1 {
                first.clone()
            } else {
                format!("{first}_{n}")
            }
        })
        .find(|slot| !record.contains_key(slot))
        .unwrap_or(first)
}

/// The knowledge block in each agent's own instruction file: added, or
/// rewritten where it is, in each file that exists outside every repository.
/// Where an agent is set up but has no such file, or its file is inside a
/// repository, that is said, and nothing is written. Also each file apply
/// should write and cannot (`<file> (<agent>'s own instructions: <why>)`).
/// Every file a block is written into is recorded, each in a slot of its own
/// ([`instruction_slots`]), so undo takes each back wherever the agent's
/// folder is when it runs.
fn instruction_steps(record: &Record) -> Result<(Vec<Step>, Vec<String>, Vec<String>)> {
    let crate::instructions::HomeKnowledge {
        compact,
        broken,
        mut unreviewed,
        unread,
    } = crate::instructions::home_knowledge()?;
    // Nothing read is not nothing known: no block is written, and the
    // agents keep the one they have.
    if let Some(line) = unread {
        return Ok((
            Vec::new(),
            Vec::new(),
            vec![format!("the knowledge blocks are not written: {line}")],
        ));
    }
    // A node that cannot be read is not in the agents' block: apply is not
    // done while it stays.
    unreviewed.extend(broken.iter().map(|broken| {
        format!(
            "{}: cannot be read as a node ({}), so it is not in the agents' block: fix the file",
            broken.path.display(),
            broken.reason
        )
    }));
    if compact.more > 0 || compact.text.len() > crate::knowledge::BLOCK_BUDGET {
        eprintln!(
            "ohjaa apply: warning: the knowledge for agents' own files (mine and machine) is over the {} bytes an \
             agent's own instruction file holds; the block holds {}",
            crate::knowledge::BLOCK_BUDGET,
            compact.summary()
        );
    }
    let mut steps = Vec::new();
    let mut not_written = Vec::new();
    for target in crate::instructions::targets() {
        let Some(file) = target.file.clone() else {
            if target.installed {
                println!(
                    "ohjaa apply: {} reads {}, which does not exist; apply creates no \
                     instruction file (create it, then apply again, to give {} the knowledge too)",
                    target.agent,
                    target.usual.display(),
                    target.agent
                );
            }
            continue;
        };
        if let Some(root) = crate::instructions::inside_repository(&file) {
            println!(
                "ohjaa apply: {} ({}'s own instructions) is inside the repository {}; one \
                 person's knowledge never goes into a file a repository shares, so it gets no \
                 block",
                file.display(),
                target.agent,
                root.display()
            );
            continue;
        }
        // A file that cannot be read, or whose block cannot be told, is said
        // and skipped: one agent's file never stops the rest of apply.
        let planned = read_or_empty(&file).and_then(|now| {
            let held = crate::knowledge::held(&now)?;
            let (new, placed) = crate::knowledge::with_block(
                &now,
                crate::knowledge::INSTRUCTIONS_BEGIN,
                &compact.text,
            )?;
            Ok((now, held, new, placed))
        });
        let (now, held, new, placed) = match planned {
            Ok(planned) => planned,
            Err(error) => {
                eprintln!(
                    "ohjaa apply: warning: not writing {} ({}'s own instructions): {error:#}; \
                     the rest is applied",
                    file.display(),
                    target.agent
                );
                not_written.push(format!(
                    "{} ({}'s own instructions: {error:#})",
                    file.display(),
                    target.agent
                ));
                continue;
            }
        };
        let (verb, what) = match held {
            crate::knowledge::Held::Other => {
                println!(
                    "ohjaa apply: {} holds a knowledge block apply did not write (`ohjaa brief \
                     --write`'s, or the person's): it is theirs, so apply leaves it and writes \
                     none there (take it out, then apply again, for apply's)",
                    file.display()
                );
                continue;
            }
            _ if new == now => continue,
            crate::knowledge::Held::Applied => (("rewrite", "rewrote"), "in"),
            crate::knowledge::Held::None => (("write", "wrote"), "into"),
        };
        let slot = instruction_slot(record, target.key, &file);
        let mut record = vec![
            (slot.clone(), file.to_string_lossy().into_owned()),
            (format!("{slot}_blank"), flag(placed.blank)),
            (format!("{slot}_newline"), flag(placed.newline)),
        ];
        // The block as written, hashed: undo verifies it before stripping
        // (WP-09). A block that cannot be re-found is recorded without a
        // hash, and undo says so rather than guessing.
        if let Some(range) = crate::knowledge::block_range(&new).ok().flatten() {
            record.push((format!("{slot}_hash"), block_hash(new[range].as_bytes())));
        }
        let said = format!(
            "the knowledge block ({}) {what} {}, {}'s own instructions",
            compact.summary(),
            file.display(),
            target.agent
        );
        steps.push(step(verb, said, record, move || {
            home::write_file(&file, &new, None)
        }));
    }
    Ok((steps, not_written, unreviewed))
}

/// Text as it was before apply: without a final newline when it had none.
fn as_it_was(text: String, newline: bool) -> String {
    if newline {
        text
    } else {
        text.strip_suffix('\n').map(str::to_owned).unwrap_or(text)
    }
}

/// `ohjaa apply --undo`: take back exactly what apply changed, and remove
/// its record. The home's history stays.
/// A file undo considers: its path, its placement, whether it was
/// recorded, its record slot (for keeping a refused block's record keys),
/// and the block hash apply recorded (WP-09).
type UndoFile = (
    PathBuf,
    crate::knowledge::Placed,
    bool,
    Option<String>,
    Option<String>,
);

pub fn undo(dry_run: bool) -> Result<i32> {
    let home = std::path::absolute(home::ohjaa_home()?)?;
    let lock = (!dry_run).then(|| home::lock(&home)).transpose()?;
    let (record, legacy) = read_record_version(&home)?;
    if legacy {
        // WP-09: a v1 record holds no block hashes; undo verifies what it
        // can — the markers and flags alone — and says so. The next apply
        // writes v2 with hashes.
        eprintln!(
            "ohjaa apply --undo: the record is {LEGACY_RECORD_SCHEMA} (legacy): blocks without \
             a recorded hash are verified by their markers and flags alone, and each is said \
             below (hashes written since then are verified)"
        );
    }
    // Blocks refused because they changed since apply wrote them: their
    // exact record keys stay, so a later undo can take them back (WP-09).
    // Key sets, not prefixes: the slot `instructions_claude` must not keep
    // the unrelated numbered slot `instructions_claude_2` (review look).
    let mut refused: Vec<Vec<String>> = Vec::new();
    let recorded = |key: &str| record.get(key).cloned();
    let yes = |key: &str| record.get(key).is_some_and(|value| value == "true");
    // A key absent from the record says nothing was changed: keep as it is.
    let newline = |key: &str| record.get(key).is_none_or(|value| value == "true");
    let mut steps: Vec<Step> = Vec::new();
    let global = gitconfig::GlobalFacts::read()?;
    let ignore = match recorded("ignore_file") {
        Some(file) => PathBuf::from(file),
        None => global.excludes_file()?,
    };
    let ignore_now = read_or_empty(&ignore)?;
    if let Some(without) = ignore_without_block(&ignore_now, yes("ignore_blank"))
        .map_err(|why| anyhow::anyhow!("{}: {why}", ignore.display()))?
    {
        // WP-09: verify the block is as apply wrote it before stripping it;
        // an edit inside it is refused, not destroyed.
        let verified = match recorded("ignore_hash") {
            Some(recorded_hash) => match ignore_block_bytes(&ignore_now) {
                Ok(Some(bytes)) => block_hash(bytes.as_bytes()) == recorded_hash,
                Ok(None) => false,
                Err(why) => return Err(anyhow::anyhow!("{}: {why}", ignore.display())),
            },
            None => {
                // WP-09 review: a hashless block is never stripped silently.
                eprintln!(
                    "ohjaa apply --undo: {}: no block hash is recorded (legacy record); \
                     the block is verified by its markers and flags alone",
                    ignore.display()
                );
                true
            }
        };
        if !verified {
            eprintln!(
                "ohjaa apply --undo: {}: the ohjaa apply block has changed since apply wrote it; \
                 it is left in place, and the record keeps it — fix it by hand, or take the block \
                 out, then undo again",
                ignore.display()
            );
            refused.push(
                record
                    .keys()
                    .filter(|key| key.starts_with("ignore_"))
                    .cloned()
                    .collect(),
            );
        } else {
            let without = as_it_was(without, newline("ignore_newline"));
            let remove_empty = yes("ignore_created");
            let made = recorded("ignore_folder").map(PathBuf::from);
            let target = ignore.clone();
            steps.push(step(
                ("remove", "removed"),
                format!("the \"ohjaa apply\" block from {}", ignore.display()),
                Vec::new(),
                move || {
                    write_or_remove(&target, &without, remove_empty)?;
                    if let Some(made) = made.filter(|_| remove_empty && !target.exists()) {
                        remove_made_folders(&target, &made);
                    }
                    Ok(())
                },
            ));
        }
    }

    steps.extend(zshrc_step(&home, &record, true)?);

    // The knowledge block apply wrote, from each agent's own file: each one
    // it wrote into (recorded, wherever the agent's folder was then), and the
    // one the agent reads now. A block apply did not write is the person's,
    // and stays. A recorded file, unreadable as a whole, refuses undo, as any
    // change it cannot take back exactly; any other is said and skipped.
    let mut files: Vec<UndoFile> = Vec::new();
    for target in crate::instructions::targets() {
        // One file is taken back once, by the first name it was recorded
        // under (a record from before slots were matched by the file itself
        // may name it twice).
        let known = |files: &[UndoFile], file: &Path| {
            files.iter().any(|(known, ..)| home::same_path(known, file))
        };
        for (slot, file) in instruction_slots(&record, target.key) {
            if known(&files, &file) {
                continue;
            }
            let placed = crate::knowledge::Placed {
                blank: yes(&format!("{slot}_blank")),
                newline: newline(&format!("{slot}_newline")),
            };
            let hash = record.get(&format!("{slot}_hash")).cloned();
            files.push((file, placed, true, Some(slot), hash));
        }
        if let Some(file) = target.file.filter(|file| !known(&files, file)) {
            files.push((file, crate::knowledge::Placed::IN_PLACE, false, None, None));
        }
    }
    for (file, placed, recorded, slot, hash) in files {
        let planned = read_or_empty(&file).and_then(|now| {
            Ok(match crate::knowledge::held(&now)? {
                crate::knowledge::Held::Applied => {
                    // WP-09: verify the block is as apply wrote it before
                    // stripping it; an edit inside it is refused, not
                    // destroyed, and the record keeps it for a later undo.
                    let verified = match &hash {
                        Some(recorded_hash) => match crate::knowledge::block_range(&now)? {
                            Some(range) => block_hash(now[range].as_bytes()) == *recorded_hash,
                            None => false,
                        },
                        None => {
                            if recorded {
                                // WP-09 review: never strip a recorded block
                                // silently without its hash.
                                eprintln!(
                                    "ohjaa apply --undo: {}: no block hash is recorded (legacy \
                                     record); the block is verified by its markers and flags alone",
                                    file.display()
                                );
                            }
                            true
                        }
                    };
                    if !verified {
                        eprintln!(
                            "ohjaa apply --undo: {}: the knowledge block has changed since apply \
                             wrote it; it is left in place, and the record keeps it — fix it by \
                             hand, or take the block out, then undo again",
                            file.display()
                        );
                        if let Some(slot) = &slot {
                            refused.push(vec![
                                slot.clone(),
                                format!("{slot}_blank"),
                                format!("{slot}_newline"),
                                format!("{slot}_hash"),
                            ]);
                        }
                        None
                    } else {
                        crate::knowledge::without_block(&now, placed)?
                    }
                }
                crate::knowledge::Held::Other => {
                    println!(
                        "ohjaa apply --undo: {}",
                        crate::instructions::left_theirs(&file)
                    );
                    None
                }
                crate::knowledge::Held::None => None,
            })
        });
        let without = match planned {
            Ok(without) => without,
            Err(error) if recorded => {
                return Err(error).with_context(|| format!("not changing {}", file.display()))
            }
            Err(error) => {
                eprintln!(
                    "ohjaa apply --undo: warning: not changing {}: {error:#}; the rest is undone",
                    file.display()
                );
                None
            }
        };
        if let Some(without) = without {
            steps.push(step(
                ("remove", "removed"),
                format!("the knowledge block from {}", file.display()),
                Vec::new(),
                move || home::write_file(&file, &without, None),
            ));
        }
    }

    // The record goes last: an undo that fails before it can run again.
    // What it holds that this undo does not take back stays in it, never
    // dropped unread, and undo says it is not done.
    let kept: Record = record
        .iter()
        .filter(|(key, _)| !taken_back(key) || refused.iter().any(|keys| keys.contains(key)))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let record_file = record_path(&home);
    let mut notes: Vec<String> = Vec::new();
    if !kept.is_empty() {
        notes.push(format!(
            "not all undone: {} keeps what this ohjaa does not take back ({})",
            record_file.display(),
            kept.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    if !refused.is_empty() {
        notes.push(format!(
            "{} {} left in place because the block changed since apply wrote it (said above); \
             the record keeps it",
            refused.len(),
            if refused.len() == 1 {
                "block"
            } else {
                "blocks"
            }
        ));
    }
    let note = (!notes.is_empty()).then(|| notes.join("; "));
    if record_file.exists() && kept.is_empty() && refused.is_empty() {
        steps.push(step(
            ("remove", "removed"),
            record_file.display().to_string(),
            Vec::new(),
            move || remove_if_present(&record_file),
        ));
    } else if kept.len() < record.len() {
        let target = home.clone();
        steps.push(step(
            ("write", "wrote"),
            format!(
                "{} with only what this ohjaa does not take back",
                record_file.display()
            ),
            Vec::new(),
            move || write_record(&target, &kept, legacy),
        ));
    }
    let code = if note.is_some() || !refused.is_empty() {
        crate::INCOMPLETE
    } else {
        0
    };

    if steps.is_empty() {
        println!("ohjaa apply --undo: nothing to undo");
        if let Some(note) = &note {
            println!("ohjaa apply --undo: {note}");
        }
        return Ok(code);
    }
    let mut done = Vec::new();
    for step in steps {
        if dry_run {
            println!("ohjaa apply --undo: {}", step.will);
            continue;
        }
        (step.run)()?;
        println!("ohjaa apply --undo: {}", step.did);
        done.push(step.did);
    }
    if dry_run {
        println!("ohjaa apply --undo: dry run; nothing was changed");
    } else {
        println!("ohjaa apply --undo: kept the home's history");
        home::commit_and_say(
            &home,
            &history_message("apply --undo", &done),
            "ohjaa apply --undo",
            lock.as_ref(),
            &[record_path(&home)],
        );
    }
    if let Some(note) = &note {
        println!("ohjaa apply --undo: {note}");
    }
    Ok(code)
}

/// Whether undo takes back what `key` records: the ignore block, the
/// terminal's line and the agents' knowledge blocks, each as apply wrote
/// them.
fn taken_back(key: &str) -> bool {
    key.starts_with("ignore_") || zshrc_key(key) || key.starts_with("instructions_")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A comment an earlier apply wrote above its line.
    const COMMENT: &str =
        "# What needs your attention, as a terminal opens (written by `ohjaa apply`).";

    fn line() -> String {
        launch_line(Path::new("/home/dev/.cargo/bin/ohjaa"))
    }

    #[test]
    fn the_block_hash_is_stable_and_sensitive() {
        // FNV-1a-64 over "a": the offset basis xored with 0x61, times the
        // prime — spelled out so the recorded hashes stay verifiable.
        assert_eq!(block_hash(b"a"), "fnv1a64:af63dc4c8601ec8c");
        assert_eq!(block_hash(b"ab"), "fnv1a64:089c4407b545986a");
        assert_ne!(block_hash(b"a"), block_hash(b"b"));
    }

    #[test]
    fn the_ignore_block_bytes_are_the_block_as_the_file_holds_it() {
        let text = format!("# mine\n\n{}\n# after\n", ignore_block().join("\n"));
        let bytes = ignore_block_bytes(&text).unwrap().unwrap();
        assert_eq!(bytes, format!("{}\n", ignore_block().join("\n")));
        assert_eq!(ignore_block_bytes("# no block\n").unwrap(), None);
    }

    #[test]
    fn the_terminal_line_an_earlier_apply_wrote_is_known_by_its_ohjaa() {
        assert_eq!(
            line(),
            "[[ -x '/home/dev/.cargo/bin/ohjaa' ]] && eval \"$('/home/dev/.cargo/bin/ohjaa' shell-init zsh)\""
        );
        assert_eq!(
            launch_target(&line()).as_deref(),
            Some(Path::new("/home/dev/.cargo/bin/ohjaa"))
        );
        // A line the person wrote is theirs.
        assert_eq!(launch_target("eval \"$(ohjaa shell-init zsh)\""), None);
    }

    /// Taken out, an ohjaa comment above it goes too, and what it replaced
    /// comes back in its place when undo asks; a blank line apply put before
    /// it goes only when it replaced nothing.
    #[test]
    fn the_terminal_line_goes_with_its_comment() {
        let replaced = [
            "# Route claude/codex through ohjaa.".to_owned(),
            "[[ -r ~/p/ohjaa-launch.zsh ]] && source ~/p/ohjaa-launch.zsh".to_owned(),
        ];
        let earlier = format!("alias ll='ls -l'\n{COMMENT}\n{}\nalias x=y\n", line());
        let plan = zshrc_without_launcher(&earlier, &replaced, false).unwrap();
        assert_eq!(
            plan.contents,
            format!("alias ll='ls -l'\n{}\nalias x=y\n", replaced.join("\n"))
        );
        assert_eq!(plan.removed, [COMMENT.to_owned(), line()]);
        assert_eq!(plan.added, replaced);
        assert_eq!(
            zshrc_without_launcher(&earlier, &[], false)
                .unwrap()
                .contents,
            "alias ll='ls -l'\nalias x=y\n"
        );
        let appended = format!("alias ll='ls -l'\n\n{COMMENT}\n{}\n", line());
        assert_eq!(
            zshrc_without_launcher(&appended, &[], true)
                .unwrap()
                .contents,
            "alias ll='ls -l'\n"
        );
        // A comment of the person's own, above it, that names no ohjaa stays.
        let theirs = format!("# my shell\n{}\n", line());
        assert_eq!(
            zshrc_without_launcher(&theirs, &[], false)
                .unwrap()
                .contents,
            "# my shell\n"
        );
        assert_eq!(zshrc_without_launcher("alias x=y\n", &[], false), None);
    }

    #[test]
    fn the_ignore_block_is_added_once_replaced_in_place_and_taken_out() {
        let block = format!("{IGNORE_BEGIN}\n.sykli/\n.ohjaa/\n{IGNORE_END}\n");
        assert_eq!(ignore_with_block("").unwrap(), (block.clone(), false));
        let mine = "*.swp\n.DS_Store\n";
        let (added, blank) = ignore_with_block(mine).unwrap();
        assert_eq!(added, format!("{mine}\n{block}"));
        assert!(blank);
        assert_eq!(ignore_with_block(&added).unwrap().0, added, "applied twice");
        assert_eq!(
            ignore_without_block(&added, true).unwrap().as_deref(),
            Some(mine)
        );
        let old = format!("*.swp\n{IGNORE_BEGIN}\n.old/\n{IGNORE_END}\n.DS_Store\n");
        assert_eq!(
            ignore_with_block(&old).unwrap().0,
            format!("*.swp\n{block}.DS_Store\n")
        );
        assert_eq!(
            ignore_without_block(&old, false).unwrap().as_deref(),
            Some("*.swp\n.DS_Store\n")
        );
        assert_eq!(ignore_without_block(mine, true).unwrap(), None);
        let open = format!("*.swp\n{IGNORE_BEGIN}\n.sykli/\n");
        assert!(ignore_with_block(&open)
            .unwrap_err()
            .contains("never closes"));
    }
}
