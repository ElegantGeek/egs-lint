// egs-lint — EGS V5.0.0 机械检查器（只读）
// 只判硬约束（FAIL→退出码 1）；软指标只报数字（INFO）；WARN 不影响退出码。
// 不判内容好坏：DUTY 越界、L1/L2/L3、触发词语义仍由 EGS 审查（AI）做。

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

const SPEC: &str = "EGS 5.0.0";
const VERSION: &str = env!("CARGO_PKG_VERSION");

const ALLOWED_TOP: &[&str] = &[
    "name",
    "description",
    "metadata",
    "license",
    "compatibility",
    "allowed-tools",
];
const REQUIRED_TOP: &[&str] = &["name", "description", "metadata"];
const REQUIRED_META: &[&str] = &["version", "category", "tags"];

// ───────────────────────── 数据结构 ─────────────────────────

#[derive(Clone, Copy, PartialEq, Debug)]
enum Quote {
    Double,
    Single,
    None,
    Block,
}

#[derive(Debug, Clone)]
struct MetaKv {
    key: String,
    value: String,
    quote: Quote,
    line: usize,
}

#[derive(Debug, Clone)]
struct Field {
    key: String,
    value: Option<String>,
    quote: Quote,
    map: Option<Vec<MetaKv>>,
    line: usize,
}

#[derive(Debug, Default)]
struct Fm {
    order: Vec<String>,
    fields: Vec<Field>,
}

#[derive(Clone, Copy, PartialEq)]
enum St {
    Pass,
    Fail,
    Warn,
}

struct Check {
    id: &'static str,
    title: &'static str,
    st: St,
    detail: String,
}

struct Report {
    path: PathBuf,
    dirname: String,
    checks: Vec<Check>,
    infos: Vec<String>,
    bytes: u64,
    sha: String,
    body_lines: usize,
    total_lines: usize,
}

impl Check {
    fn pass(id: &'static str, title: &'static str, detail: String) -> Self {
        Check { id, title, st: St::Pass, detail }
    }
    fn fail(id: &'static str, title: &'static str, detail: String) -> Self {
        Check { id, title, st: St::Fail, detail }
    }
    fn warn(id: &'static str, title: &'static str, detail: String) -> Self {
        Check { id, title, st: St::Warn, detail }
    }
}

// ───────────────────────── frontmatter 解析 ─────────────────────────

fn parse_frontmatter(lines: &[&str]) -> Result<(Fm, usize), String> {
    if lines.is_empty() {
        return Err("空文件".to_string());
    }
    let first = lines[0].trim_end();
    if first != "---" {
        return Err(format!("第 1 行不是 ---（实际：{}）", truncate(first, 30)));
    }
    let mut close = None;
    for i in 1..lines.len() {
        if lines[i].trim_end() == "---" {
            close = Some(i);
            break;
        }
    }
    let close = close.ok_or_else(|| "frontmatter 未闭合（找不到收尾 ---）".to_string())?;
    let body = &lines[1..close];

    let mut fm = Fm::default();
    let mut i = 0usize;
    while i < body.len() {
        let raw = body[i];
        if raw.trim().is_empty() {
            i += 1;
            continue;
        }
        if raw.starts_with(' ') || raw.starts_with('\t') {
            return Err(format!(
                "frontmatter 第 {} 行缩进无所属字段：{}",
                i + 2,
                truncate(raw.trim(), 30)
            ));
        }
        let (k, rest) = match split_kv(raw) {
            Some(x) => x,
            None => {
                return Err(format!(
                    "frontmatter 第 {} 行不是 key: value：{}",
                    i + 2,
                    truncate(raw, 40)
                ))
            }
        };
        if k.is_empty() {
            return Err(format!("frontmatter 第 {} 行 key 为空", i + 2));
        }
        let rest_trim = rest.trim();
        if rest_trim.is_empty() {
            // 嵌套映射
            let mut sub: Vec<MetaKv> = Vec::new();
            let mut j = i + 1;
            while j < body.len() {
                let l = body[j];
                if l.trim().is_empty() {
                    j += 1;
                    continue;
                }
                if !(l.starts_with(' ') || l.starts_with('\t')) {
                    break;
                }
                let t = l.trim();
                let (sk, sv) = match split_kv(t) {
                    Some(x) => x,
                    None => {
                        return Err(format!(
                            "frontmatter 第 {} 行无法解析：{}",
                            j + 2,
                            truncate(t, 40)
                        ))
                    }
                };
                let (val, q) = parse_scalar(sv.trim());
                sub.push(MetaKv { key: sk.to_string(), value: val, quote: q, line: j + 2 });
                j += 1;
            }
            fm.order.push(k.to_string());
            fm.fields.push(Field {
                key: k.to_string(),
                value: None,
                quote: Quote::None,
                map: Some(sub),
                line: i + 2,
            });
            i = j;
        } else {
            let (val, q) = parse_scalar(rest_trim);
            fm.order.push(k.to_string());
            fm.fields.push(Field {
                key: k.to_string(),
                value: Some(val),
                quote: q,
                map: None,
                line: i + 2,
            });
            i += 1;
        }
    }
    Ok((fm, close))
}

fn split_kv(s: &str) -> Option<(&str, &str)> {
    let idx = s.find(':')?;
    let k = s[..idx].trim();
    if k.is_empty() {
        return None;
    }
    Some((k, &s[idx + 1..]))
}

fn parse_scalar(s: &str) -> (String, Quote) {
    let t = s.trim();
    if t.is_empty() {
        return (String::new(), Quote::None);
    }
    if t.starts_with('>') || t.starts_with('|') {
        return (t.to_string(), Quote::Block);
    }
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        return (unescape_double(&t[1..t.len() - 1]), Quote::Double);
    }
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return (t[1..t.len() - 1].replace("''", "'"), Quote::Single);
    }
    (t.to_string(), Quote::None)
}

fn unescape_double(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(o) => {
                    out.push('\\');
                    out.push(o);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn field<'a>(fm: &'a Fm, key: &str) -> Option<&'a Field> {
    fm.fields.iter().find(|f| f.key == key)
}

fn meta_val<'a>(fm: &'a Fm, key: &str) -> Option<&'a str> {
    field(fm, "metadata")
        .and_then(|f| f.map.as_ref())
        .and_then(|m| m.iter().find(|kv| kv.key == key))
        .map(|kv| kv.value.as_str())
}

fn truncate(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        format!("{}…", t)
    } else {
        t
    }
}

// ───────────────────────── H3 描述版本 ─────────────────────────

fn parse_desc_version(d: &str) -> Option<String> {
    let rest = d.strip_prefix('V')?;
    let b = rest.as_bytes();
    let mut i = 0usize;
    for part in 0..3 {
        let st = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == st {
            return None;
        }
        if part < 2 {
            if i >= b.len() || b[i] != b'.' {
                return None;
            }
            i += 1;
        }
    }
    let v = &rest[..i];
    let tail = &rest[i..];
    let tail_t = tail.trim_start();
    let mut ch = tail_t.chars();
    match ch.next() {
        Some('·') | Some('・') | Some('•') => Some(v.to_string()),
        _ => None,
    }
}

fn is_semver(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

// ───────────────────────── H5 绝对路径 ─────────────────────────

fn scan_abs_paths(lines: &[&str]) -> (Vec<String>, Vec<String>) {
    let mut hard: Vec<String> = Vec::new();
    let mut soft: Vec<String> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let ln = i + 1;
        for pat in ["/home/", "/Users/", "/root/"] {
            if l.contains(pat) {
                hard.push(format!("L{} 含 {}", ln, pat));
            }
        }
        // Windows 盘符： X:\ —— 盘符前须有边界，避开 http:\ / a:\ 之类误判
        let b = l.as_bytes();
        for j in 0..b.len() {
            if b[j].is_ascii_alphabetic()
                && j + 2 < b.len()
                && b[j + 1] == b':'
                && b[j + 2] == b'\\'
            {
                let boundary = j == 0
                    || !(b[j - 1].is_ascii_alphanumeric()
                        || b[j - 1] == b'/'
                        || b[j - 1] == b'\\'
                        || b[j - 1] == b':'
                        || b[j - 1] == b'_'
                        || b[j - 1] == b'.');
                if boundary {
                    hard.push(format!("L{} 含 {}:\\", ln, b[j] as char));
                    break;
                }
            }
        }
        for pat in ["/storage/", "/sdcard/", "/mnt/", "/data/"] {
            if l.contains(pat) {
                soft.push(format!("L{} 含 {}（若为设备常量可忽略）", ln, pat));
            }
        }
    }
    (hard, soft)
}

// ───────────────────────── H6 键 ─────────────────────────

fn is_key_token(s: &str) -> bool {
    let n = s.len();
    if n == 0 || n > 6 {
        return false;
    }
    let b = s.as_bytes();
    if !b[0].is_ascii_uppercase() {
        return false;
    }
    b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// 返回行内所有反引号片段的 (起始字节, 内容)
fn backtick_spans(line: &str) -> Vec<(usize, String)> {
    let idxs: Vec<usize> = line.match_indices('`').map(|(i, _)| i).collect();
    let mut res = Vec::new();
    let mut k = 0usize;
    while k + 1 < idxs.len() {
        let a = idxs[k];
        let b = idxs[k + 1];
        res.push((a, line[a + 1..b].to_string()));
        k += 2;
    }
    res
}

fn strip_list_prefix(mut t: &str) -> &str {
    loop {
        let before = t;
        t = t.trim_start();
        for p in ["- ", "* ", "+ ", "> "] {
            if let Some(r) = t.strip_prefix(p) {
                t = r;
                break;
            }
        }
        if t == before {
            // 编号 "12. "
            let d = t.chars().take_while(|c| c.is_ascii_digit()).count();
            if d > 0 {
                let b = t.as_bytes();
                if b.get(d) == Some(&b'.') && b.get(d + 1) == Some(&b' ') {
                    t = &t[d + 2..];
                }
            }
        }
        if t == before {
            break;
        }
    }
    t.trim_start()
}

fn preceded_nonspace(line: &str, byte_idx: usize) -> Option<char> {
    line[..byte_idx].chars().rev().find(|c| !c.is_whitespace())
}

struct KeyScan {
    /// (token, 总次数, 定义次数)
    stats: Vec<(String, usize, usize)>,
    pass_part: String,
    warn_part: Option<String>,
}

fn scan_keys(lines: &[&str], start: usize) -> KeyScan {
    let mut map: BTreeMap<String, Vec<(usize, bool)>> = BTreeMap::new();
    let mut in_code = false;
    for (i, l) in lines.iter().enumerate() {
        if i < start {
            continue;
        }
        let t = l.trim_start();
        if t.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        let spans = backtick_spans(l);
        if spans.is_empty() {
            continue;
        }
        let cand_count = spans.iter().filter(|(_, s)| is_key_token(s)).count();
        let stripped = strip_list_prefix(l);
        for (pos, tok) in &spans {
            if !is_key_token(tok) {
                continue;
            }
            let mut is_def = false;
            let bt = format!("`{}`", tok);
            if stripped.starts_with(&bt) {
                is_def = true;
            }
            if !is_def && cand_count >= 2 {
                if let Some(c) = preceded_nonspace(l, *pos) {
                    if c == '：' || c == '·' {
                        is_def = true;
                    }
                }
            }
            map.entry(tok.clone()).or_default().push((i + 1, is_def));
        }
    }

    let mut pass_list: Vec<String> = Vec::new();
    let mut warns: Vec<String> = Vec::new();
    let mut stats: Vec<(String, usize, usize)> = Vec::new();

    for (tok, occs) in &map {
        let total = occs.len();
        if total < 2 {
            continue; // 单次出现：不构成键，也不报
        }
        let defs = occs.iter().filter(|o| o.1).count();
        stats.push((tok.clone(), total, defs));
        if defs > 0 {
            pass_list.push(format!("{}×{}", tok, total));
        } else {
            warns.push(format!("候选键 `{}` 出现 {} 次未见定义（可能是缩写/变量名）", tok, total));
        }
    }

    KeyScan {
        stats,
        pass_part: pass_list.join(" "),
        warn_part: if warns.is_empty() { None } else { Some(warns.join("；")) },
    }
}

// ───────────────────────── 行数 / 步骤 ─────────────────────────

fn count_lines(lines: &[&str], start: usize) -> (usize, usize) {
    let mut body = 0usize;
    let mut skipped = 0usize;
    let mut in_code = false;
    for l in &lines[start..] {
        let t = l.trim();
        if t.starts_with("```") {
            in_code = !in_code;
            skipped += 1;
            continue;
        }
        if in_code {
            skipped += 1;
            continue;
        }
        if t.is_empty() {
            continue;
        }
        if t.starts_with('|') {
            skipped += 1;
            continue;
        }
        body += 1;
    }
    (body, skipped)
}

/// 流程节范围：只认标题含「流程」的 `##` 节；没有则 None（不检查步骤）
fn flow_range(lines: &[&str], start: usize) -> Option<(usize, usize)> {
    let mut s: Option<usize> = None;
    for i in start..lines.len() {
        let t = lines[i].trim_start();
        if t.starts_with("## ") || t.starts_with("# ") {
            if let Some(begin) = s {
                return Some((begin, i));
            }
            if t.starts_with("## ") && t.contains("流程") {
                s = Some(i + 1);
            }
        }
    }
    s.map(|begin| (begin, lines.len()))
}

fn scan_steps(lines: &[&str], start: usize) -> (usize, Vec<usize>) {
    let Some((a, section_end)) = flow_range(lines, start) else {
        return (0, Vec::new());
    };
    let mut step_idx: Vec<usize> = Vec::new();
    let mut in_code = false;
    for i in a..section_end {
        let t = lines[i].trim_start();
        if t.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            continue;
        }
        let d = t.chars().take_while(|c| c.is_ascii_digit()).count();
        if d > 0 {
            let b = t.as_bytes();
            if b.get(d) == Some(&b'.') && b.get(d + 1) == Some(&b' ') {
                step_idx.push(i);
            }
        }
    }
    let total = step_idx.len();
    let mut missing: Vec<usize> = Vec::new();
    for (k, &i) in step_idx.iter().enumerate() {
        let end = step_idx.get(k + 1).copied().unwrap_or(section_end);
        let has = lines[i..end].iter().any(|l| l.contains("出口"));
        if !has {
            missing.push(k + 1);
        }
    }
    (total, missing)
}

// ───────────────────────── H4 配套分类 ─────────────────────────

const DOC_NAMES: &[&str] = &["references", "reference", "docs", "doc"];
const DOC_EXTS: &[&str] = &["md", "mdx", "txt", "rst", "pdf", "doc", "docx"];
const PROG_NAMES: &[&str] = &[
    "Makefile", "makefile", "Dockerfile", "Containerfile", "Justfile", "justfile", "CMakeLists.txt",
    "requirements.txt", "gradlew", "mvnw",
];
const PROG_EXTS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "ps1", "bat", "cmd", "py", "pyw", "js", "mjs", "cjs", "ts", "rb",
    "pl", "pm", "lua", "php", "rs", "go", "java", "kt", "kts", "c", "cc", "cpp", "cxx", "h", "hh",
    "hpp", "cs", "swift", "dart", "scala", "exe", "jar", "so", "dll", "dylib", "wasm", "pyc",
    "class", "toml", "json", "yaml", "yml", "lock", "mod", "sum", "gradle", "mk", "cmake",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Doc,
    Prog,
    Other,
}

/// 单个文件分类：点文件放行 → 白名单优先于文档后缀 → 文档后缀 → 程序化后缀/可执行位 → 其余。
fn classify_file(name: &str, path: &Path) -> FileKind {
    if name.starts_with('.') {
        return FileKind::Prog;
    }
    if PROG_NAMES.contains(&name) {
        return FileKind::Prog;
    }
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    if DOC_EXTS.contains(&ext) {
        FileKind::Doc
    } else if PROG_EXTS.contains(&ext) || is_executable(path) {
        FileKind::Prog
    } else {
        FileKind::Other
    }
}

#[derive(Clone, PartialEq, Eq)]
enum DirScan {
    Doc { hits: Vec<String> },
    Other { hits: Vec<String> },
    Empty,
    Clean,
}

/// 递归扫描子目录：文档文件/文档目录命中归 Doc；非程序化配套文件归 Other；无任何文件归 Empty；其余 Clean。
fn scan_dir(dir: &Path) -> DirScan {
    let mut docs: Vec<String> = Vec::new();
    let mut others: Vec<String> = Vec::new();
    let mut files = 0usize;
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return DirScan::Empty,
    };
    for e in rd.flatten() {
        let p = e.path();
        let n = e.file_name().to_string_lossy().to_string();
        let lower = n.to_ascii_lowercase();
        let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(p.is_dir());
        if is_dir {
            if DOC_NAMES.contains(&lower.as_str()) {
                docs.push(format!("{}/", n));
            } else {
                match scan_dir(&p) {
                    DirScan::Doc { hits } => {
                        docs.append(&mut hits.into_iter().map(|h| format!("{}/{}", n, h)).collect());
                    }
                    DirScan::Other { hits } => {
                        others.append(&mut hits.into_iter().map(|h| format!("{}/{}", n, h)).collect());
                    }
                    DirScan::Empty => others.push(format!("{}/（空目录）", n)),
                    DirScan::Clean => files += 1,
                }
            }
        } else {
            files += 1;
            match classify_file(&n, &p) {
                FileKind::Doc => docs.push(n),
                FileKind::Prog => {}
                FileKind::Other => others.push(n),
            }
        }
    }
    if !docs.is_empty() {
        DirScan::Doc { hits: docs }
    } else if !others.is_empty() {
        DirScan::Other { hits: others }
    } else if files == 0 {
        DirScan::Empty
    } else {
        DirScan::Clean
    }
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    false
}

// ───────────────────────── 单个 skill 检查 ─────────────────────────

fn lint_skill(path: &Path) -> Report {
    let dirname = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    let raw = match fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            return Report {
                path: path.to_path_buf(),
                dirname,
                checks: vec![Check::fail("H0", "读取", format!("读取失败：{}", e))],
                infos: vec![],
                bytes: 0,
                sha: String::new(),
                body_lines: 0,
                total_lines: 0,
            }
        }
    };
    let sha = sha256_hex(&raw);
    let bytes = raw.len() as u64;

    let text = match String::from_utf8(raw) {
        Ok(t) => t,
        Err(_) => {
            return Report {
                path: path.to_path_buf(),
                dirname,
                checks: vec![Check::fail("H0", "读取", "不是合法 UTF-8".to_string())],
                infos: vec![],
                bytes,
                sha,
                body_lines: 0,
                total_lines: 0,
            }
        }
    };

    let lines: Vec<&str> = text.lines().collect();
    let total_lines = lines.len();
    let mut checks: Vec<Check> = Vec::new();
    let mut infos: Vec<String> = Vec::new();

    // ── H1 ──
    let mut fm_opt: Option<Fm> = None;
    let mut fm_close: usize = 0;
    match parse_frontmatter(&lines) {
        Err(e) => {
            checks.push(Check::fail("H1", "frontmatter", e));
        }
        Ok((fm, close)) => {
            fm_close = close;
            let mut issues: Vec<String> = Vec::new();
            let mut seen_top: BTreeSet<&str> = BTreeSet::new();
            for f in &fm.fields {
                if !seen_top.insert(f.key.as_str()) {
                    issues.push(format!("顶层字段 `{}` 重复（L{}）", f.key, f.line));
                }
                if !ALLOWED_TOP.contains(&f.key.as_str()) {
                    issues.push(format!("顶层字段 `{}` 不在规范内（L{}）", f.key, f.line));
                }
            }
            for r in REQUIRED_TOP {
                if !fm.fields.iter().any(|f| f.key == *r) {
                    issues.push(format!("缺顶层字段 `{}`", r));
                }
            }
            let mut meta_desc = String::new();
            if let Some(mf) = fm.fields.iter().find(|f| f.key == "metadata") {
                match &mf.map {
                    None => issues.push(format!("`metadata` 不是映射（L{}）", mf.line)),
                    Some(kvs) => {
                        let mut seen_meta: BTreeSet<&str> = BTreeSet::new();
                        for kv in kvs {
                            if !seen_meta.insert(kv.key.as_str()) {
                                issues.push(format!("metadata.{} 重复（L{}）", kv.key, kv.line));
                            }
                            if !matches!(kv.quote, Quote::Double | Quote::Single) {
                                issues.push(format!(
                                    "metadata.{} 不是带引号字符串（L{}）",
                                    kv.key, kv.line
                                ));
                            }
                        }
                        for r in REQUIRED_META {
                            if !kvs.iter().any(|k| k.key == *r) {
                                issues.push(format!("metadata 缺 `{}`", r));
                            }
                        }
                        meta_desc = format!("metadata {} 项全字符串", kvs.len());
                    }
                }
            }
            if let Some(d) = fm.fields.iter().find(|f| f.key == "description") {
                if d.quote != Quote::Double {
                    issues.push(format!("description 不是双引号（L{}）", d.line));
                }
            }
            if issues.is_empty() {
                checks.push(Check::pass(
                    "H1",
                    "frontmatter",
                    format!("顶层 {} 字段 · {}", fm.fields.len(), meta_desc),
                ));
            } else {
                checks.push(Check::fail("H1", "frontmatter", issues.join("；")));
            }
            let head: Vec<&str> = fm.order.iter().take(3).map(|s| s.as_str()).collect();
            if head != ["name", "description", "metadata"] {
                infos.push(format!(
                    "INFO 顶层字段顺序：{}（期望 name → description → metadata）",
                    fm.order.join(" → ")
                ));
            }
            fm_opt = Some(fm);
        }
    }

    // ── H2 name ──
    let mut name_issues: Vec<String> = Vec::new();
    let name_val = fm_opt
        .as_ref()
        .and_then(|fm| field(fm, "name"))
        .and_then(|f| f.value.clone())
        .unwrap_or_default()
        .trim()
        .to_string();
    if fm_opt.is_none() {
        name_issues.push("frontmatter 不可解析，取不到 name".to_string());
    } else if name_val.is_empty() {
        name_issues.push("name 为空".to_string());
    } else {
        let n = name_val.chars().count();
        if n > 64 {
            name_issues.push(format!("name 长度 {} > 64", n));
        }
        let mut ok = true;
        let mut prev_dash = false;
        for c in name_val.chars() {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                prev_dash = false;
            } else if c == '-' {
                if prev_dash {
                    ok = false;
                }
                prev_dash = true;
            } else {
                ok = false;
            }
        }
        if name_val.starts_with('-') || name_val.ends_with('-') {
            ok = false;
        }
        if !ok {
            name_issues.push(format!("name `{}` 不合规（小写字母/数字/单连字符）", name_val));
        }
        if name_val != dirname {
            name_issues.push(format!("name `{}` ≠ 目录名 `{}`", name_val, dirname));
        }
    }
    if name_issues.is_empty() {
        checks.push(Check::pass("H2", "name", format!("{} == 目录名", name_val)));
    } else {
        checks.push(Check::fail("H2", "name", name_issues.join("；")));
    }

    // ── H3 版本 ──
    let mut v_issues: Vec<String> = Vec::new();
    let desc = fm_opt
        .as_ref()
        .and_then(|fm| field(fm, "description"))
        .and_then(|f| f.value.clone())
        .unwrap_or_default();
    let md_version = fm_opt
        .as_ref()
        .and_then(|fm| meta_val(fm, "version"))
        .unwrap_or("")
        .to_string();

    if fm_opt.is_none() {
        v_issues.push("frontmatter 不可解析，取不到版本".to_string());
    } else {
        match parse_desc_version(&desc) {
            None => v_issues.push("description 未以「V<semver> · 」开头".to_string()),
            Some(v) => {
                if !is_semver(&v) {
                    v_issues.push(format!("description 的 V{} 不是 semver", v));
                }
                if md_version.is_empty() {
                    v_issues.push("metadata.version 缺失".to_string());
                } else if md_version != v {
                    v_issues.push(format!("description 的 V{} ≠ metadata.version {}", v, md_version));
                }
            }
        }
        if !md_version.is_empty() && !is_semver(&md_version) {
            v_issues.push(format!("metadata.version `{}` 不是 semver", md_version));
        }
        let dl = desc.chars().count();
        if dl > 1024 {
            v_issues.push(format!("description {} 字 > 1024", dl));
        }
    }
    if v_issues.is_empty() {
        checks.push(Check::pass(
            "H3",
            "版本",
            format!(
                "V{} == version {}",
                parse_desc_version(&desc).unwrap_or_default(),
                md_version
            ),
        ));
    } else {
        checks.push(Check::fail("H3", "版本", v_issues.join("；")));
    }

    // ── H4 单正文（允许程序化配套）──
    let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("SKILL.md").to_string();
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut docs: Vec<String> = Vec::new();
    let mut progs: Vec<String> = Vec::new();
    let mut others: Vec<String> = Vec::new();
    let mut h4_err: Option<String> = None;
    match fs::read_dir(dir) {
        Ok(rd) => {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if n == fname {
                    continue;
                }
                let p = e.path();
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(p.is_dir());
                let lower = n.to_ascii_lowercase();
                if is_dir {
                    if DOC_NAMES.contains(&lower.as_str()) {
                        docs.push(format!("{}/", n));
                        continue;
                    }
                    match scan_dir(&p) {
                        DirScan::Doc { hits } => {
                            let leaf = hits.iter().find(|h| !h.ends_with('/')).cloned().unwrap_or_default();
                            docs.push(format!("{}/（含文档 {}）", n, leaf));
                        }
                        DirScan::Other { hits } => {
                            let leaf = hits.iter().find(|h| !h.ends_with('/')).cloned().unwrap_or_default();
                            others.push(format!("{}/（含非程序化配套 {}）", n, leaf));
                        }
                        DirScan::Empty => others.push(format!("{}/（空目录）", n)),
                        DirScan::Clean => progs.push(format!("{}/", n)),
                    }
                } else {
                    match classify_file(&n, &p) {
                        FileKind::Doc => docs.push(n),
                        FileKind::Prog => progs.push(n),
                        FileKind::Other => others.push(n),
                    }
                }
            }
        }
        Err(e) => h4_err = Some(format!("读目录失败：{}", e)),
    }
    docs.sort();
    progs.sort();
    others.sort();
    if let Some(e) = h4_err {
        checks.push(Check::fail("H4", "单正文", e));
    } else if !docs.is_empty() || !others.is_empty() {
        let mut parts: Vec<String> = Vec::new();
        if !docs.is_empty() {
            parts.push(format!("另有文档 {} 项：{}", docs.len(), docs.join(", ")));
        }
        if !others.is_empty() {
            parts.push(format!("非程序化配套 {} 项：{}", others.len(), others.join(", ")));
        }
        checks.push(Check::fail(
            "H4",
            "单正文",
            format!(
                "{}（正文只许 SKILL.md；只可带程序化配套：代码/脚本/可执行/工程文件，见 PROG）",
                parts.join("；")
            ),
        ));
    } else if progs.is_empty() {
        checks.push(Check::pass("H4", "单正文", "目录只有 SKILL.md".to_string()));
    } else {
        checks.push(Check::pass(
            "H4",
            "单正文",
            format!("SKILL.md + 程序化配套 {} 项：{}", progs.len(), progs.join(", ")),
        ));
    }

    // ── H5 绝对路径 ──
    let (h5_hard, h5_soft) = scan_abs_paths(&lines);
    if h5_hard.is_empty() {
        checks.push(Check::pass("H5", "绝对路径", "0 处本机绝对路径".to_string()));
    } else {
        checks.push(Check::fail("H5", "绝对路径", h5_hard.join("；")));
    }
    for s in h5_soft {
        infos.push(format!("INFO {}", s));
    }

    // ── H6 键 ──
    let scan_start = if fm_opt.is_some() { fm_close + 1 } else { 0 };
    let ks = scan_keys(&lines, scan_start);
    match &ks.warn_part {
        None => {
            let d = if ks.pass_part.is_empty() {
                "无键".to_string()
            } else {
                ks.pass_part.clone()
            };
            checks.push(Check::pass("H6", "键", d));
        }
        Some(w) => {
            let d = if ks.pass_part.is_empty() {
                w.clone()
            } else {
                format!("{}；{}", ks.pass_part, w)
            };
            checks.push(Check::warn("H6", "键", d));
        }
    }

    // ── H7 触发词 ──
    let mut trig_issues: Vec<String> = Vec::new();
    if fm_opt.is_none() {
        trig_issues.push("frontmatter 不可解析，取不到 description".to_string());
    } else if let Some(p) = desc.find("触发词") {
        let rest = &desc[p + "触发词".len()..];
        let rest_t = rest
            .trim_start_matches(|c| c == '：' || c == ':' || c == ' ' || c == '\t')
            .trim();
        let empty = rest_t.is_empty()
            || rest_t.chars().all(|c| matches!(c, '。' | '.' | '…' | '；' | ';' | '，' | ','));
        if empty {
            trig_issues.push("description「触发词：」后为空".to_string());
        }
    } else {
        trig_issues.push("description 缺「触发词：…」".to_string());
    }
    if trig_issues.is_empty() {
        checks.push(Check::pass("H7", "触发词", "含「触发词：…」".to_string()));
    } else {
        checks.push(Check::fail("H7", "触发词", trig_issues.join("；")));
    }

    // ── H8 简介一句话（EGS 5.0 软项：不合格只 WARN）──
    if fm_opt.is_some() {
        let intro_raw = match desc.find("触发词") {
            Some(i) => &desc[..i],
            None => desc.as_str(),
        };
        let intro = intro_raw.trim();
        let n = intro.chars().filter(|c| matches!(c, '。' | '！' | '？' | '!' | '?')).count();
        let body_t = intro
            .trim_end_matches(|c| matches!(c, '。' | '！' | '？' | '!' | '?' | '；' | ';' | ' ' | '\t' | '，' | ','))
            .trim();
        if body_t.is_empty() {
            checks.push(Check::warn("H8", "简介一句话", "description 缺简介（V<版本> · 一句话简介）".to_string()));
        } else if n > 1 {
            checks.push(Check::warn("H8", "简介一句话", format!("简介 {} 句（EGS 5.0 标准：一句话、简洁明了）", n)));
        } else {
            checks.push(Check::pass("H8", "简介一句话", format!("一句话（{} 字）", body_t.chars().count())));
        }
    } else {
        checks.push(Check::warn("H8", "简介一句话", "frontmatter 不可解析，取不到 description".to_string()));
    }

    // ── INFO ──
    let (body, skipped) = count_lines(&lines, scan_start);
    infos.push(format!(
        "INFO 行数：总 {} · 正文非空 {}（代码块/表 {} 行不计）",
        total_lines, body, skipped
    ));
    let (nsteps, missing) = scan_steps(&lines, scan_start);
    if nsteps == 0 {
        infos.push("INFO 步骤：无「流程」节或未编号（跳过）".to_string());
    } else if missing.is_empty() {
        infos.push(format!("INFO 步骤：{} 步，均含「出口」", nsteps));
    } else {
        infos.push(format!(
            "INFO 步骤：{} 步，无「出口」的步：第 {} 步",
            nsteps,
            missing.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" / ")
        ));
    }
    let dl = desc.chars().count();
    let has_trigger = desc.contains("触发词：") || desc.contains("触发词:");
    infos.push(format!(
        "INFO description：{} 字 · 触发词：{}",
        dl,
        if has_trigger { "有" } else { "无" }
    ));
    if let Some(cat) = fm_opt.as_ref().and_then(|fm| meta_val(fm, "category")) {
        let std_cat = cat == "workflow" || cat == "config";
        infos.push(format!(
            "INFO category：{}{}",
            cat,
            if std_cat { "" } else { "（非 workflow/config）" }
        ));
    }
    if !ks.stats.is_empty() {
        let parts: Vec<String> = ks
            .stats
            .iter()
            .map(|(t, n, d)| format!("{}×{}(定义{})", t, n, d))
            .collect();
        infos.push(format!("INFO 键计数：{}", parts.join(" ")));
    }
    infos.push(format!("INFO {} B · sha256 {}", bytes, &sha[..sha.len().min(12)]));

    Report {
        path: path.to_path_buf(),
        dirname,
        checks,
        infos,
        bytes,
        sha,
        body_lines: body,
        total_lines,
    }
}

impl Report {
    fn fails(&self) -> usize {
        self.checks.iter().filter(|c| c.st == St::Fail).count()
    }
    fn warns(&self) -> usize {
        self.checks.iter().filter(|c| c.st == St::Warn).count()
    }
    fn status_of(&self, id: &str) -> &'static str {
        match self.checks.iter().find(|c| c.id == id) {
            Some(c) => match c.st {
                St::Pass => "✓",
                St::Fail => "✗",
                St::Warn => "!",
            },
            None => "-",
        }
    }
}

// ───────────────────────── 输出 ─────────────────────────

fn print_report(r: &Report) {
    println!("{}", r.path.display());
    for c in &r.checks {
        let tag = match c.st {
            St::Pass => "PASS",
            St::Fail => "FAIL",
            St::Warn => "WARN",
        };
        println!("  [{}] {} {} — {}", tag, c.id, c.title, c.detail);
    }
    for i in &r.infos {
        println!("  {}", i);
    }
    let f = r.fails();
    if f == 0 {
        println!("  [结果] PASS");
    } else {
        println!("  [结果] FAIL（{} 项硬错）", f);
    }
    println!();
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn print_json(reports: &[Report]) {
    println!("[");
    for (i, r) in reports.iter().enumerate() {
        let result = if r.fails() == 0 { "PASS" } else { "FAIL" };
        let mut s = String::new();
        s.push_str("  {");
        s.push_str(&format!(
            "\"path\": \"{}\", ",
            json_escape(&r.path.display().to_string())
        ));
        s.push_str(&format!("\"name\": \"{}\", ", json_escape(&r.dirname)));
        s.push_str(&format!("\"result\": \"{}\", ", result));
        s.push_str(&format!("\"fail_count\": {}, ", r.fails()));
        s.push_str(&format!("\"warn_count\": {}, ", r.warns()));
        s.push_str(&format!("\"total_lines\": {}, ", r.total_lines));
        s.push_str(&format!("\"body_lines\": {}, ", r.body_lines));
        s.push_str(&format!("\"bytes\": {}, ", r.bytes));
        s.push_str(&format!("\"sha256\": \"{}\", ", r.sha));
        s.push_str("\"checks\": [");
        let cs: Vec<String> = r
            .checks
            .iter()
            .map(|c| {
                format!(
                    "{{\"id\": \"{}\", \"status\": \"{}\", \"detail\": \"{}\"}}",
                    c.id,
                    match c.st {
                        St::Pass => "PASS",
                        St::Fail => "FAIL",
                        St::Warn => "WARN",
                    },
                    json_escape(&c.detail)
                )
            })
            .collect();
        s.push_str(&cs.join(", "));
        s.push_str("], \"info\": [");
        let is: Vec<String> = r.infos.iter().map(|x| format!("\"{}\"", json_escape(x))).collect();
        s.push_str(&is.join(", "));
        s.push_str("]}");
        if i + 1 < reports.len() {
            s.push(',');
        }
        println!("{}", s);
    }
    println!("]");
}

fn print_summary(reports: &[Report]) {
    let name_w = reports
        .iter()
        .map(|r| r.dirname.chars().count())
        .chain(std::iter::once(4))
        .max()
        .unwrap_or(4)
        + 2;
    println!("spec: {}", SPEC);
    println!(
        "{:<width$} {:<4} {:>2} {:>2} {:>2} {:>2} {:>2} {:>2} {:>2}  {:<9} {}",
        "name",
        "结果",
        "H1",
        "H2",
        "H3",
        "H4",
        "H5",
        "H6",
        "H7",
        "正文/总",
        "警告",
        width = name_w
    );
    println!("{}", "-".repeat(name_w + 45));
    let mut pass = 0usize;
    let mut fail = 0usize;
    for r in reports {
        let res = if r.fails() == 0 { "PASS" } else { "FAIL" };
        if r.fails() == 0 {
            pass += 1;
        } else {
            fail += 1;
        }
        println!(
            "{:<width$} {:<4} {:>2} {:>2} {:>2} {:>2} {:>2} {:>2} {:>2}  {:<9} {}",
            r.dirname,
            res,
            r.status_of("H1"),
            r.status_of("H2"),
            r.status_of("H3"),
            r.status_of("H4"),
            r.status_of("H5"),
            r.status_of("H6"),
            r.status_of("H7"),
            format!("{}/{}", r.body_lines, r.total_lines),
            r.warns(),
            width = name_w
        );
    }
    println!();
    println!("合计 {} 个：PASS {} · FAIL {}", reports.len(), pass, fail);
}

// ───────────────────────── sha256 ─────────────────────────

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg: Vec<u8> = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::with_capacity(64);
    for x in &h {
        out.push_str(&format!("{:08x}", x));
    }
    out
}

// ───────────────────────── CLI ─────────────────────────

fn usage() {
    println!(
        "egs-lint {} — EGS V5.0.0 机械检查器（只读，不改文件）\n\
\n\
用法: egs-lint [选项] <路径>...\n\
  路径可以是 SKILL.md，或 skill 目录，或包含多个 skill 子目录的根目录。\n\
\n\
选项:\n\
  -s, --summary   一行一个 skill 的摘要表\n\
  -j, --json      输出 JSON\n\
  -h, --help      显示帮助\n\
  -V, --version   显示版本\n\
\n\
退出码: 0 全部硬项通过 · 1 有硬项 FAIL · 2 用法/读取错误\n\
只判硬项: H1 frontmatter · H2 name · H3 版本 · H4 单正文 · H5 绝对路径 · H6 键 · H7 触发词\n\
软项（H8 简介一句话 / 行数 / 出口 / 键计数）只报提示，不影响退出码。",
        VERSION
    );
}

fn collect(paths: &[String]) -> Result<Vec<PathBuf>, String> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        let pb = PathBuf::from(p);
        let md = fs::metadata(&pb).map_err(|e| format!("{}: {}", p, e))?;
        if md.is_file() {
            out.push(pb);
        } else if md.is_dir() {
            let sk = pb.join("SKILL.md");
            if sk.is_file() {
                out.push(sk);
            } else {
                let mut subs: Vec<PathBuf> = Vec::new();
                let rd = fs::read_dir(&pb).map_err(|e| format!("{}: {}", p, e))?;
                for e in rd.flatten() {
                    let child = e.path();
                    if child.is_dir() && child.join("SKILL.md").is_file() {
                        subs.push(child.join("SKILL.md"));
                    }
                }
                subs.sort();
                if subs.is_empty() {
                    return Err(format!("{}: 没有找到 SKILL.md", p));
                }
                out.extend(subs);
            }
        } else {
            return Err(format!("{}: 既不是文件也不是目录", p));
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut summary = false;
    let mut json = false;
    let mut paths: Vec<String> = Vec::new();

    for a in &args {
        match a.as_str() {
            "-h" | "--help" => {
                usage();
                return;
            }
            "-V" | "--version" => {
                println!("egs-lint {} (spec {})", VERSION, SPEC);
                return;
            }
            "-s" | "--summary" => summary = true,
            "-j" | "--json" => json = true,
            other if other.starts_with('-') => {
                eprintln!("egs-lint: 未知选项 {}", other);
                eprintln!("用 egs-lint --help 查看用法");
                process::exit(2);
            }
            _ => paths.push(a.clone()),
        }
    }

    if paths.is_empty() {
        eprintln!("egs-lint: 至少给一个路径（SKILL.md 或目录）。egs-lint --help 查看用法");
        process::exit(2);
    }

    let files = match collect(&paths) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("egs-lint: {}", e);
            process::exit(2);
        }
    };

    let reports: Vec<Report> = files.iter().map(|p| lint_skill(p)).collect();

    if json {
        print_json(&reports);
    } else if summary {
        print_summary(&reports);
    } else {
        println!("egs-lint {} · spec {} · 只读机械检查（不判内容）", VERSION, SPEC);
        println!("{}", "─".repeat(60));
        for r in &reports {
            print_report(r);
        }
        if reports.len() > 1 {
            let pass = reports.iter().filter(|r| r.fails() == 0).count();
            println!("合计 {} 个：PASS {} · FAIL {}", reports.len(), pass, reports.len() - pass);
        }
    }

    let any_fail = reports.iter().any(|r| r.fails() > 0);
    process::exit(if any_fail { 1 } else { 0 });
}