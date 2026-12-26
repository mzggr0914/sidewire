#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
use anyhow::{Context, Result};
#[cfg(any(target_os = "android", test))]
use sidewire_protocol::{PtyCompleteRequest, PtyCompleteResult};
#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
#[derive(Clone)]
struct CachedDirEntry {
    name: String,
    is_dir: bool,
}

#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
struct CachedDirectory {
    loaded_at: Instant,
    entries: Arc<Vec<CachedDirEntry>>,
}

#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
static DIRECTORY_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedDirectory>>> = OnceLock::new();
#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
const DIRECTORY_CACHE_TTL: Duration = Duration::from_millis(750);
#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
const DIRECTORY_CACHE_LIMIT: usize = 64;
#[cfg(any(target_os = "android", test))]
const MAX_COMPLETION_CANDIDATES: usize = 256;

#[cfg(any(target_os = "android", test))]
#[derive(Default)]
struct Token {
    start: usize,
    segment: usize,
    text: String,
    quote: Option<char>,
    dangling_escape: bool,
}

#[cfg(any(target_os = "android", test))]
fn token_at(line: &str, cursor: usize) -> Token {
    let mut token = Token::default();
    let mut chars = line[..cursor].char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if token.quote == Some(ch) {
            token.quote = None;
        } else if ch == '\\' && token.quote != Some('\'') {
            let Some(&(_, next)) = chars.peek() else {
                token.dangling_escape = true;
                break;
            };
            if token.quote.is_none() || matches!(next, '$' | '\x60' | '"' | '\\' | '\n') {
                chars.next();
                if next != '\n' {
                    token.text.push(next);
                }
            } else {
                token.text.push(ch);
            }
        } else if token.quote.is_none() && matches!(ch, '\'' | '"') {
            token.quote = Some(ch);
        } else if token.quote.is_none() && (" \t\n|;&()<>".contains(ch)) {
            token.start = index + ch.len_utf8();
            token.text.clear();
            if "|;&()\n".contains(ch) {
                token.segment = token.start;
            }
        } else {
            token.text.push(ch);
        }
    }
    token
}

#[cfg(any(target_os = "android", test))]
fn command_context<'a>(line: &'a str, token: &Token) -> (bool, Option<&'a str>) {
    let before = line[token.segment..token.start].trim();
    if before.is_empty() {
        return (true, None);
    }
    (false, before.split_whitespace().next())
}

#[cfg(any(target_os = "android", test))]
fn shrink_common_prefix(prefix: &mut String, value: &str) {
    while !value.starts_with(prefix.as_str()) {
        if prefix.pop().is_none() {
            break;
        }
    }
}

#[cfg(test)]
fn common_completion_prefix(values: &[String]) -> String {
    let Some(first) = values.first() else {
        return String::new();
    };
    let mut prefix = first.clone();
    for value in &values[1..] {
        shrink_common_prefix(&mut prefix, value);
        if prefix.is_empty() {
            break;
        }
    }
    prefix
}

#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
fn completion_entries(path: &Path) -> Result<Arc<Vec<CachedDirEntry>>> {
    let cache = DIRECTORY_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cached) = cache.get(path)
            && cached.loaded_at.elapsed() <= DIRECTORY_CACHE_TTL
        {
            return Ok(cached.entries.clone());
        }
    }

    let mut entries = Vec::new();
    for entry in fs::read_dir(path)
        .with_context(|| format!("read completion directory {}", path.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let is_dir = file_type.is_dir()
            || (file_type.is_symlink()
                && entry
                    .metadata()
                    .map(|metadata| metadata.is_dir())
                    .unwrap_or(false));
        entries.push(CachedDirEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            is_dir,
        });
    }

    let entries = Arc::new(entries);
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.len() >= DIRECTORY_CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(
        path.to_path_buf(),
        CachedDirectory {
            loaded_at: Instant::now(),
            entries: entries.clone(),
        },
    );
    Ok(entries)
}

#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
fn process_env(pid: u32, key: &str) -> Option<String> {
    let data = fs::read(format!("/proc/{pid}/environ")).ok()?;
    let prefix = format!("{key}=");
    data.split(|byte| *byte == 0).find_map(|entry| {
        let text = std::str::from_utf8(entry).ok()?;
        text.strip_prefix(&prefix).map(str::to_owned)
    })
}

#[cfg(any(target_os = "android", test))]
fn finish_completion(
    request: &PtyCompleteRequest,
    token: &Token,
    cursor: usize,
    mut candidates: Vec<String>,
) -> PtyCompleteResult {
    // Do not insert terminal control sequences or submit multiple lines via Tab.
    candidates.retain(|s| !s.chars().any(char::is_control));
    candidates.sort_unstable();
    candidates.dedup();
    let candidate_count = candidates.len() as u32;
    let mut line = request.line.clone();
    let mut position = cursor;
    if let Some(first) = candidates.first() {
        let mut prefix = first.clone();
        for candidate in &candidates[1..] {
            shrink_common_prefix(&mut prefix, candidate);
            if prefix.is_empty() {
                break;
            }
        }
        // Preserve the user's spelling, including quotes, ~/ and prior escapes.
        let mut extra = String::new();
        for ch in prefix.strip_prefix(&token.text).unwrap_or_default().chars() {
            match token.quote {
                Some('\'') if ch == '\'' => extra.push_str("'\\''"),
                Some('"') if matches!(ch, '"' | '\\' | '$' | '\x60') => {
                    extra.push('\\');
                    extra.push(ch);
                }
                None if ch.is_ascii()
                    && !ch.is_ascii_alphanumeric()
                    && !"/_.-+,:@%".contains(ch) =>
                {
                    extra.push('\\');
                    extra.push(ch);
                }
                _ => extra.push(ch),
            }
        }
        position += extra.len();
        if candidate_count == 1
            && let Some(quote) = token.quote
        {
            let tail = &line[cursor..];
            if tail.is_empty() {
                extra.push(quote);
            }
            if !prefix.ends_with('/') && (tail.is_empty() || tail.starts_with(quote)) {
                position += 1;
            }
        }
        line.insert_str(cursor, &extra);
    }
    candidates.truncate(MAX_COMPLETION_CANDIDATES);
    PtyCompleteResult {
        line,
        cursor: position as u32,
        candidates,
        candidate_count,
    }
}

#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
fn complete_program(
    pid: u32,
    request: &PtyCompleteRequest,
    token: &Token,
    cursor: usize,
) -> Result<PtyCompleteResult> {
    let typed = token.text.as_str();
    let path = process_env(pid, "PATH").unwrap_or_else(|| {
        "/product/bin:/apex/com.android.runtime/bin:/system_ext/bin:/system/bin:/system/xbin:/vendor/bin"
            .into()
    });
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for directory in path.split(':').filter(|path| !path.is_empty()) {
        let Ok(entries) = completion_entries(Path::new(directory)) else {
            continue;
        };
        for entry in entries.iter() {
            if entry.is_dir || !entry.name.starts_with(typed) || !seen.insert(entry.name.clone()) {
                continue;
            }
            candidates.push(entry.name.clone());
        }
    }
    Ok(finish_completion(request, token, cursor, candidates))
}

#[cfg(any(target_os = "android", all(target_os = "linux", test)))]
pub(super) fn complete_pty_path(
    pid: u32,
    request: &PtyCompleteRequest,
) -> Result<PtyCompleteResult> {
    let mut cursor = (request.cursor as usize).min(request.line.len());
    while cursor > 0 && !request.line.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let token = token_at(&request.line, cursor);
    if token.dangling_escape {
        return Ok(finish_completion(request, &token, cursor, Vec::new()));
    }
    let typed = token.text.as_str();
    let (command_position, command) = command_context(&request.line, &token);
    if command_position && !typed.contains('/') {
        return complete_program(pid, request, &token, cursor);
    }
    let expand_home = request.line[token.start..cursor].starts_with('~');
    if typed == "~" && expand_home {
        return Ok(finish_completion(
            request,
            &token,
            cursor,
            vec!["~/".into()],
        ));
    }

    let split = typed.rfind('/').map(|index| index + 1).unwrap_or(0);
    let (directory_text, needle) = typed.split_at(split);
    let cwd = fs::read_link(format!("/proc/{pid}/cwd"))
        .with_context(|| format!("read PTY cwd for pid {pid}"))?;
    let search_dir =
        if let Some(relative) = directory_text.strip_prefix("~/").filter(|_| expand_home) {
            process_env(pid, "HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| cwd.clone())
                .join(relative)
        } else if directory_text.starts_with('/') {
            PathBuf::from(directory_text)
        } else if directory_text.is_empty() {
            cwd
        } else {
            cwd.join(directory_text)
        };

    let directory_only = command == Some("cd");
    let mut candidates = Vec::new();
    let Ok(entries) = completion_entries(&search_dir) else {
        // A vanished or mistyped directory must not terminate the shell.
        return Ok(finish_completion(request, &token, cursor, candidates));
    };
    for entry in entries.iter() {
        if !entry.name.starts_with(needle) || (directory_only && !entry.is_dir) {
            continue;
        }
        let mut candidate = format!("{directory_text}{}", entry.name);
        if entry.is_dir {
            candidate.push('/');
        }
        candidates.push(candidate);
    }
    Ok(finish_completion(request, &token, cursor, candidates))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete(line: &str, cursor: usize, names: &[&str]) -> PtyCompleteResult {
        finish_completion(
            &PtyCompleteRequest {
                line: line.into(),
                cursor: cursor as u32,
            },
            &token_at(line, cursor),
            cursor,
            names.iter().map(|s| s.to_string()).collect(),
        )
    }

    #[test]
    fn finds_path_token_after_shell_separator() {
        let line = "echo ok && cd /sys/cl";
        assert_eq!(token_at(line, line.len()).start, 14);
    }

    #[test]
    fn skips_opening_quote_in_path_token() {
        let line = "cat \"foo bar/ba";
        let token = token_at(line, line.len());
        assert_eq!(token.text, "foo bar/ba");
        assert_eq!(token.quote, Some('"'));
    }

    #[test]
    fn finds_common_candidate_prefix() {
        let values = vec!["class/".into(), "classes.dex".into()];
        assert_eq!(common_completion_prefix(&values), "class");
    }

    #[test]
    fn detects_command_position_after_separator() {
        let line = "echo ok && getpr";
        assert_eq!(
            command_context(line, &token_at(line, line.len())),
            (true, None)
        );
    }

    #[test]
    fn detects_cd_argument_context() {
        let line = "cd /sys/cl";
        assert_eq!(
            command_context(line, &token_at(line, line.len())),
            (false, Some("cd"))
        );
    }

    #[test]
    fn consecutive_tabs_keep_one_path_argument() {
        let dir = complete("cd MP", 5, &["MP Manager/"]);
        assert_eq!(dir.line, r"cd MP\ Manager/");
        let line = dir.line + "Ex";
        let next = complete(&line, line.len(), &["MP Manager/Extracted APKs/"]);
        assert_eq!(next.line, r"cd MP\ Manager/Extracted\ APKs/");
        assert_eq!(
            token_at(&next.line, next.cursor as usize).text,
            "MP Manager/Extracted APKs/"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lookup_reuses_escaped_or_quoted_directories_on_disk() {
        let dir = std::env::temp_dir().join(format!("sidewire-complete-{}", rand::random::<u64>()));
        let nested = dir.join("MP Manager/Extracted APKs");
        fs::create_dir_all(&nested).unwrap();
        let file = nested.join("피아노 타일 2 v1.13.8.apks");
        fs::write(&file, []).unwrap();
        for quote in ["", "\"", "'"] {
            let mut line = format!("mv {quote}{}/", dir.display());
            let mut cursor = line.len();
            for partial in ["MP", "Ex", "피"] {
                line.insert_str(cursor, partial);
                let result = complete_pty_path(
                    std::process::id(),
                    &PtyCompleteRequest {
                        line,
                        cursor: (cursor + partial.len()) as u32,
                    },
                )
                .unwrap();
                assert_eq!(result.candidate_count, 1);
                line = result.line;
                cursor = result.cursor as usize;
            }
            assert_eq!(cursor, line.len());
            assert_eq!(token_at(&line, cursor).text, file.to_str().unwrap());
        }
        fs::remove_file(&file).unwrap();
        fs::remove_dir(nested).unwrap();
        fs::remove_dir(dir.join("MP Manager")).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn quoted_directories_keep_cursor_inside_and_files_close_once() {
        let dir = complete("cd \"MP", 6, &["MP Manager/"]);
        assert_eq!(dir.line, "cd \"MP Manager/\"");
        assert_eq!(dir.cursor as usize, dir.line.len() - 1);
        let file = complete(
            "mv \"피\" /sdcard",
            "mv \"피".len(),
            &["피아노 타일 2.apks"],
        );
        assert_eq!(file.line, "mv \"피아노 타일 2.apks\" /sdcard");
        assert_eq!(&file.line[file.cursor as usize..], " /sdcard");
        let multi = complete("cd 'M", 5, &["MP A/", "MP B/"]);
        assert_eq!(multi.line, "cd 'MP ");
    }

    #[test]
    fn metacharacters_round_trip_in_each_quoting_mode() {
        for line in ["cat f", "cat 'f", "cat \"f"] {
            let name = "foo's ($x) & \"a\"\\b;😀";
            let out = complete(line, line.len(), &[name, "f\nbad"]);
            let parsed = token_at(&out.line, out.cursor as usize);
            assert_eq!(parsed.text, name);
            assert_eq!(parsed.quote, None);
            assert_eq!(out.candidate_count, 1);
        }
    }
}
