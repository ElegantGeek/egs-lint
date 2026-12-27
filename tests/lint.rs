// egs-lint 集成测试（仅标准库，无第三方 dev-dependencies）
//
// 运行：cargo test
// 二进制路径来自 cargo 注入的 CARGO_BIN_EXE_egs-lint；
// 每个用例在 std::env::temp_dir() 下用「进程号 + 毫秒时间戳 + 计数器」建唯一临时目录，
// Fixture Drop 时整体清理。skill 目录名必须等于 frontmatter 的 name（H2）。

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{self, Command, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const BIN: &str = env!("CARGO_BIN_EXE_egs-lint");

// ───────────────────────── 极简 JSON 解析（仅够解析本工具输出） ─────────────────────────

mod json {
    #[derive(Debug, Clone)]
    pub enum Val {
        Null,
        Bool,
        Num(f64),
        Str(String),
        Arr(Vec<Val>),
        Obj(Vec<(String, Val)>),
    }

    impl Val {
        pub fn get(&self, key: &str) -> Option<&Val> {
            match self {
                Val::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
                _ => None,
            }
        }
        pub fn as_str(&self) -> Option<&str> {
            match self {
                Val::Str(s) => Some(s),
                _ => None,
            }
        }
        pub fn as_f64(&self) -> Option<f64> {
            match self {
                Val::Num(n) => Some(*n),
                _ => None,
            }
        }
    }

    struct P<'a> {
        b: &'a [u8],
        i: usize,
    }

    pub fn parse(input: &str) -> Result<Val, String> {
        let mut p = P { b: input.as_bytes(), i: 0 };
        let v = p.value()?;
        p.ws();
        if p.i != p.b.len() {
            Err(format!("JSON 末尾仍有剩余字符 @{}", p.i))
        } else {
            Ok(v)
        }
    }

    impl<'a> P<'a> {
        fn ws(&mut self) {
            while matches!(self.b.get(self.i), Some(c) if c.is_ascii_whitespace()) {
                self.i += 1;
            }
        }
        fn peek(&self) -> Option<u8> {
            self.b.get(self.i).copied()
        }

        fn value(&mut self) -> Result<Val, String> {
            self.ws();
            match self.peek() {
                Some(b'{') => self.obj(),
                Some(b'[') => self.arr(),
                Some(b'"') => Ok(Val::Str(self.str()?)),
                Some(b't') => self.lit("true", Val::Bool),
                Some(b'f') => self.lit("false", Val::Bool),
                Some(b'n') => self.lit("null", Val::Null),
                Some(_) => self.num(),
                None => Err("JSON 为空".into()),
            }
        }

        fn lit(&mut self, word: &str, v: Val) -> Result<Val, String> {
            if self.b.get(self.i..self.i + word.len()) == Some(word.as_bytes()) {
                self.i += word.len();
                Ok(v)
            } else {
                Err(format!("JSON 字面量错误 @{}", self.i))
            }
        }

        fn obj(&mut self) -> Result<Val, String> {
            self.i += 1; // '{'
            let mut pairs = Vec::new();
            self.ws();
            if self.peek() == Some(b'}') {
                self.i += 1;
                return Ok(Val::Obj(pairs));
            }
            loop {
                self.ws();
                let k = self.str()?;
                self.ws();
                if self.peek() != Some(b':') {
                    return Err("JSON 对象缺冒号".into());
                }
                self.i += 1;
                let v = self.value()?;
                pairs.push((k, v));
                self.ws();
                match self.peek() {
                    Some(b',') => {
                        self.i += 1;
                    }
                    Some(b'}') => {
                        self.i += 1;
                        break;
                    }
                    _ => return Err("JSON 对象分隔符错误".into()),
                }
            }
            Ok(Val::Obj(pairs))
        }

        fn arr(&mut self) -> Result<Val, String> {
            self.i += 1; // '['
            let mut items = Vec::new();
            self.ws();
            if self.peek() == Some(b']') {
                self.i += 1;
                return Ok(Val::Arr(items));
            }
            loop {
                items.push(self.value()?);
                self.ws();
                match self.peek() {
                    Some(b',') => {
                        self.i += 1;
                    }
                    Some(b']') => {
                        self.i += 1;
                        break;
                    }
                    _ => return Err("JSON 数组分隔符错误".into()),
                }
            }
            Ok(Val::Arr(items))
        }

        fn str(&mut self) -> Result<String, String> {
            if self.peek() != Some(b'"') {
                return Err("JSON 字符串缺引号".into());
            }
            self.i += 1;
            let mut out = String::new();
            while let Some(c) = self.peek() {
                self.i += 1;
                match c {
                    b'"' => return Ok(out),
                    b'\\' => {
                        let e = self.peek().ok_or_else(|| "JSON 转义在结尾".to_string())?;
                        self.i += 1;
                        match e {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let hex = std::str::from_utf8(self.b.get(self.i..self.i + 4).ok_or("u 转义截断")?)
                                    .map_err(|_| "u 转义非 UTF-8")?;
                                let code = u32::from_str_radix(hex, 16).map_err(|_| "u 转义非十六进制")?;
                                self.i += 4;
                                out.push(char::from_u32(code).ok_or("u 转义码点非法")?);
                            }
                            o => {
                                out.push('\\');
                                out.push(o as char);
                            }
                        }
                    }
                    _ => out.push(c as char),
                }
            }
            Err("JSON 字符串未闭合".into())
        }

        fn num(&mut self) -> Result<Val, String> {
            let start = self.i;
            while matches!(
                self.peek(),
                Some(c) if c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'+' | b'e' | b'E')
            ) {
                self.i += 1;
            }
            let s = std::str::from_utf8(&self.b[start..self.i]).map_err(|_| "JSON 数字非 UTF-8")?;
            s.parse::<f64>().map(Val::Num).map_err(|_| format!("JSON 数字解析失败: {s}"))
        }
    }
}

// ───────────────────────── fixture 辅助 ─────────────────────────

struct Fixture {
    root: PathBuf,
    dir: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

enum Entry {
    File {
        rel: &'static str,
        content: &'static str,
        mode: u32,
    },
    Dir {
        rel: &'static str,
    },
}

fn file(rel: &'static str, content: &'static str) -> Entry {
    Entry::File { rel, content, mode: 0o644 }
}

fn exec_file(rel: &'static str, content: &'static str) -> Entry {
    Entry::File { rel, content, mode: 0o755 }
}

fn dir(rel: &'static str) -> Entry {
    Entry::Dir { rel }
}

/// 建一个合规骨架 skill；desc/version/body 可覆盖，entries 为额外配套文件/目录。
fn make_fixture(skill: &str, desc: &str, version: &str, body: &str, entries: &[Entry]) -> Fixture {
    let root = std::env::temp_dir().join(format!(
        "egs-lint-lint-{}-{}-{}",
        process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
        COUNTER.fetch_add(1, Ordering::SeqCst),
    ));
    let dir = root.join(skill);
    fs::create_dir_all(&dir).unwrap();

    let fm = format!(
        "---\nname: {skill}\ndescription: \"{desc}\"\nmetadata:\n  version: \"{version}\"\n  category: \"workflow\"\n  tags: \"demo\"\n---\n\n{body}"
    );
    fs::write(dir.join("SKILL.md"), fm).unwrap();

    for e in entries {
        match e {
            Entry::File { rel, content, mode } => {
                let p = dir.join(rel);
                if let Some(parent) = p.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(&p, content).unwrap();
                fs::set_permissions(&p, fs::Permissions::from_mode(*mode)).unwrap();
            }
            Entry::Dir { rel } => {
                fs::create_dir_all(dir.join(rel)).unwrap();
            }
        }
    }

    Fixture { root, dir }
}

fn run_lint(args: &[&str]) -> (ExitStatus, String, String) {
    let out = Command::new(BIN)
        .args(args)
        .output()
        .expect("启动 egs-lint 二进制失败");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status, stdout, stderr)
}

fn compliant_desc() -> &'static str {
    "V1.0.0 · 合规示例。触发词：演示"
}

fn compliant_body() -> &'static str {
    "# 示例技能\n\n## 流程\n\n1. 第一步：准备就绪，出口。\n"
}

// ───────────────────────── 用例 ─────────────────────────

/// 1) 合规 skill → 退出码 0，输出含 PASS 且无 FAIL。
#[test]
fn compliant_skill_exits_0_and_reports_pass() {
    let fx = make_fixture("demo-skill", compliant_desc(), "1.0.0", compliant_body(), &[]);
    let (status, stdout, _) = run_lint(&[fx.dir.join("SKILL.md").to_str().unwrap()]);
    assert_eq!(status.code(), Some(0), "stdout:\n{stdout}");
    assert!(stdout.contains("PASS"), "stdout:\n{stdout}");
    assert!(!stdout.contains("FAIL"), "stdout:\n{stdout}");
}

/// 2) `-s` 摘要模式：表头/分字段/合计等关键字段齐全，退出码 0。
#[test]
fn summary_mode_prints_table_fields() {
    let fx = make_fixture("demo-skill", compliant_desc(), "1.0.0", compliant_body(), &[]);
    let (status, stdout, _) = run_lint(&["-s", fx.dir.to_str().unwrap()]);
    assert_eq!(status.code(), Some(0), "stdout:\n{stdout}");
    for kw in [
        "spec:",
        "结果",
        "H1",
        "H2",
        "H3",
        "H4",
        "H5",
        "H6",
        "H7",
        "demo-skill",
        "合计",
        "PASS",
    ] {
        assert!(stdout.contains(kw), "摘要输出缺关键字 {kw}:\n{stdout}");
    }
}

/// 3) `-j` JSON 模式：输出可解析为数组，含预期键，result PASS、fail_count 0，checks 含 H1–H7。
#[test]
fn json_mode_is_parseable_with_expected_keys() {
    let fx = make_fixture("demo-skill", compliant_desc(), "1.0.0", compliant_body(), &[]);
    let (status, stdout, _) = run_lint(&["-j", fx.dir.to_str().unwrap()]);
    assert_eq!(status.code(), Some(0), "stdout:\n{stdout}");

    let arr = match json::parse(stdout.trim()) {
        Ok(json::Val::Arr(a)) => a,
        Ok(other) => panic!("JSON 顶层不是数组: {other:?}\n{stdout}"),
        Err(e) => panic!("JSON 解析失败: {e}\n{stdout}"),
    };
    assert_eq!(arr.len(), 1, "JSON 报告数:\n{stdout}");
    let r = &arr[0];

    for key in [
        "path",
        "name",
        "result",
        "fail_count",
        "warn_count",
        "total_lines",
        "body_lines",
        "bytes",
        "sha256",
        "checks",
        "info",
    ] {
        assert!(r.get(key).is_some(), "JSON 缺键 {key}:\n{stdout}");
    }
    assert_eq!(
        r.get("result").and_then(|v| v.as_str()),
        Some("PASS"),
        "stdout:\n{stdout}"
    );
    assert_eq!(
        r.get("fail_count").and_then(|v| v.as_f64()),
        Some(0.0),
        "stdout:\n{stdout}"
    );

    let checks = match r.get("checks") {
        Some(json::Val::Arr(c)) => c,
        _ => panic!("checks 不是数组:\n{stdout}"),
    };
    let ids: Vec<&str> = checks
        .iter()
        .filter_map(|c| c.get("id").and_then(|v| v.as_str()))
        .collect();
    for h in ["H1", "H2", "H3", "H4", "H5", "H6", "H7"] {
        assert!(ids.contains(&h), "checks 缺 {h}: {ids:?}\n{stdout}");
    }
}

/// 4) 无参数 → 退出码 2（用法错误）。
#[test]
fn no_args_exits_code_2() {
    let (status, _, stderr) = run_lint(&[]);
    assert_eq!(status.code(), Some(2), "stderr:\n{stderr}");
    assert!(stderr.contains("至少给一个路径"), "stderr:\n{stderr}");
}

/// 5) H3：description 的 V<版本> 与 metadata.version 不一致 → FAIL，退出码非 0。
#[test]
fn h3_desc_version_mismatch_fails() {
    let fx = make_fixture(
        "h3-mismatch",
        "V2.0.0 · 版本不一致。触发词：演示",
        "1.0.0",
        compliant_body(),
        &[],
    );
    let (status, stdout, _) = run_lint(&[fx.dir.to_str().unwrap()]);
    assert_ne!(status.code(), Some(0), "stdout:\n{stdout}");
    assert!(stdout.contains("FAIL"), "stdout:\n{stdout}");
    assert!(stdout.contains("H3"), "stdout:\n{stdout}");
}

/// 6) H5：正文含本机绝对路径 → FAIL，退出码非 0。
#[test]
fn h5_body_abs_path_fails() {
    let body = "# 示例技能\n\n参见 /home/user/secret/plan.md。\n";
    let fx = make_fixture("h5-abs", compliant_desc(), "1.0.0", body, &[]);
    let (status, stdout, _) = run_lint(&[fx.dir.to_str().unwrap()]);
    assert_ne!(status.code(), Some(0), "stdout:\n{stdout}");
    assert!(stdout.contains("FAIL"), "stdout:\n{stdout}");
    assert!(stdout.contains("H5"), "stdout:\n{stdout}");
}

/// 7) H7：description 缺「触发词：…」→ FAIL，退出码非 0。
#[test]
fn h7_missing_trigger_word_fails() {
    let fx = make_fixture(
        "h7-notrig",
        "V1.0.0 · 合规示例，无触发词",
        "1.0.0",
        compliant_body(),
        &[],
    );
    let (status, stdout, _) = run_lint(&[fx.dir.to_str().unwrap()]);
    assert_ne!(status.code(), Some(0), "stdout:\n{stdout}");
    assert!(stdout.contains("FAIL"), "stdout:\n{stdout}");
    assert!(stdout.contains("H7"), "stdout:\n{stdout}");
}

/// 8) 正文无「流程」节 → 只出 INFO（跳过步骤编号检查），退出码 0，不 FAIL。
#[test]
fn no_flow_section_reports_info_only_exit_0() {
    let body = "# 示例技能\n\n这里是纯说明正文，没有流程节。\n";
    let fx = make_fixture("no-flow", compliant_desc(), "1.0.0", body, &[]);
    let (status, stdout, _) = run_lint(&[fx.dir.to_str().unwrap()]);
    assert_eq!(status.code(), Some(0), "stdout:\n{stdout}");
    assert!(
        stdout.contains("INFO 步骤：无「流程」节或未编号（跳过）"),
        "stdout:\n{stdout}"
    );
    assert!(!stdout.contains("FAIL"), "stdout:\n{stdout}");
}

/// 9) H4「单正文」各情形（按改动后语义）：
/// 允许：仅 SKILL.md / 程序后缀 / 可执行无后缀脚本 / 白名单名 / 工程点文件 / 递归无文档程序目录；
/// 拒绝：普通二进制 / 额外文档 / references·docs 目录 / 空目录 / 递归含文档目录。
#[test]
fn h4_single_body_allowed_and_forbidden_companions() {
    let cases: &[(&str, &[Entry], bool)] = &[
        // —— PASS ——
        ("h4-only-md", &[], true),
        (
            "h4-py-helper",
            &[file("helper.py", "print(1)\n")],
            true,
        ),
        (
            "h4-sh-run",
            &[file("run.sh", "#!/bin/sh\n")],
            true,
        ),
        (
            "h4-exec-noext",
            &[exec_file("deploy", "#!/bin/sh\nexit 0\n")],
            true,
        ),
        (
            "h4-makefile",
            &[file("Makefile", "all:\n")],
            true,
        ),
        (
            "h4-dockerfile",
            &[file("Dockerfile", "FROM alpine\n")],
            true,
        ),
        (
            "h4-requirements",
            &[file("requirements.txt", "serde\n")],
            true,
        ),
        (
            "h4-gradlew",
            &[file("gradlew", "#!/bin/sh\n")],
            true,
        ),
        (
            "h4-mvnw",
            &[file("mvnw", "#!/bin/sh\n")],
            true,
        ),
        (
            "h4-cmake",
            &[file("CMakeLists.txt", "cmake_minimum_required(3.20)\n")],
            true,
        ),
        (
            "h4-dot-gitignore",
            &[file(".gitignore", "target/\n")],
            true,
        ),
        (
            "h4-dot-editorconfig",
            &[file(".editorconfig", "root = true\n")],
            true,
        ),
        (
            "h4-scripts-py",
            &[file("scripts/run.py", "print(1)\n")],
            true,
        ),
        // —— FAIL ——
        (
            "h4-data-bin",
            &[file("data.bin", "binary blob\n")],
            false,
        ),
        (
            "h4-notes-md",
            &[file("NOTES.md", "备注\n")],
            false,
        ),
        (
            "h4-extra-txt",
            &[file("extra.txt", "备注\n")],
            false,
        ),
        (
            "h4-manual-pdf",
            &[file("manual.pdf", "%PDF-1.4\n")],
            false,
        ),
        ("h4-references-dir", &[dir("references")], false),
        ("h4-docs-dir", &[dir("docs")], false),
        ("h4-empty-dir", &[dir("empty")], false),
        (
            "h4-assets-guide",
            &[file("assets/guide.md", "指南\n")],
            false,
        ),
        ("h4-assets-references", &[dir("assets/references")], false),
    ];

    for (skill, entries, expect_pass) in cases {
        let fx = make_fixture(skill, compliant_desc(), "1.0.0", compliant_body(), entries);
        let (status, stdout, _) = run_lint(&[fx.dir.to_str().unwrap()]);
        let code = status.code();
        if *expect_pass {
            assert_eq!(code, Some(0), "[{skill}] 期望通过，stdout:\n{stdout}");
            assert!(!stdout.contains("FAIL"), "[{skill}] 不应出现 FAIL:\n{stdout}");
        } else {
            assert_ne!(code, Some(0), "[{skill}] 期望 FAIL，stdout:\n{stdout}");
            assert!(
                stdout.contains("[FAIL] H4"),
                "[{skill}] 期望 H4 FAIL:\n{stdout}"
            );
        }
    }
}
