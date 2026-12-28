"""Write solution/ overlays for the rgx-* tasks: copy the pinned ripgrep file and apply the
reference change. Rerun after re-cloning eval/repos/ripgrep (tag 14.1.1)."""
import os

HERE = os.path.dirname(os.path.abspath(__file__))
RG = os.path.join(HERE, "..", "repos", "ripgrep")

EDITS = {
    "rgx-buffer": [("crates/searcher/src/line_buffer.rs", "DEFAULT_BUFFER_CAPACITY: usize = 64 * (1 << 10); // 64 KB",
                    "DEFAULT_BUFFER_CAPACITY: usize = 256 * (1 << 10); // 256 KB")],
    "rgx-pigz": [("crates/cli/src/decompress.rs", 'ARGS_GZIP: &[&str] = &["gzip", "-d", "-c"];',
                  'ARGS_GZIP: &[&str] = &["pigz", "-d", "-c"];')],
    "rgx-ignorefile": [("crates/core/flags/hiargs.rs", 'builder.add_custom_ignore_filename(".rgignore");',
                        'builder.add_custom_ignore_filename(".rgignore");\n            builder.add_custom_ignore_filename(".agentignore");')],
    "rgx-exitcode": [("crates/core/main.rs", "    } else if messages::errored() {\n        ExitCode::from(2)",
                      "    } else if messages::errored() {\n        ExitCode::from(3)")],
    "rgx-suggest": [("crates/core/flags/parse.rs", "THRESHOLD: f64 = 0.4;", "THRESHOLD: f64 = 0.3;")],
    "rgx-zed": [("crates/printer/src/hyperlink_aliases.rs", '    ("vscodium", "vscodium://file{path}:{line}:{column}"),\n',
                 '    ("vscodium", "vscodium://file{path}:{line}:{column}"),\n    ("zed", "zed://file{path}:{line}:{column}"),\n')],
    "rgx-binmsg": [("crates/printer/src/standard.rs", '"binary file matches (found {:?} byte around offset {})\\n"',
                    '"file nhị phân có kết quả khớp (tìm thấy byte {:?} quanh vị trí {})\\n"')],
    "rgx-nofiles": [("crates/core/main.rs", '"No files were searched, which means ripgrep probably \\',
                     '"Không có file nào được tìm kiếm, which means ripgrep probably \\')],
    "rgx-gleam": [("crates/ignore/src/default_types.rs", '    (&["gn"], &["*.gn", "*.gni"]),\n',
                   '    (&["gleam"], &["*.gleam"]),\n    (&["gn"], &["*.gn", "*.gni"]),\n')],
    "rgx-ctxsep": [("crates/printer/src/standard.rs", 'separator_context: Arc::new(Some(b"--".to_vec())),',
                    'separator_context: Arc::new(Some(b"==".to_vec())),'),
                   ("crates/core/flags/lowargs.rs", 'ContextSeparator(Some(BString::from("--")))',
                    'ContextSeparator(Some(BString::from("==")))')],
    "rgx-color": [("crates/printer/src/color.rs", '"line:fg:green"', '"line:fg:blue"')],
    "rgx-stats": [("crates/core/main.rs", "{searches} files searched", "{searches} file đã tìm kiếm")],
    "rgx-threads": [("crates/core/flags/hiargs.rs", "available_parallelism().map_or(1, |n| n.get()).min(12)",
                     "available_parallelism().map_or(1, |n| n.get()).min(16)")],
    "rgx-tzst": [("crates/cli/src/decompress.rs", '    add("*.zstd", ARGS_ZSTD, &mut cmds);\n',
                  '    add("*.zstd", ARGS_ZSTD, &mut cmds);\n    add("*.tzst", ARGS_ZSTD, &mut cmds);\n')],
    # the message is printed in two places (16 and 20 spaces deep); both must change
    "rgx-omitted": [("crates/printer/src/standard.rs", "\n" + " " * n + 'self.write(b"[Omitted long context line]")',
                     "\n" + " " * n + 'self.write("[Đã bỏ qua dòng ngữ cảnh quá dài]".as_bytes())') for n in (16, 20)],
    "rgx-pipfile": [("crates/ignore/src/default_types.rs", '(&["toml"], &["*.toml", "Cargo.lock"]),',
                     '(&["toml"], &["*.toml", "Cargo.lock", "Pipfile"]),')],
    "rgx-mmap": [("crates/core/flags/hiargs.rs", "if paths.paths.len() <= 10", "if paths.paths.len() <= 32")],
    "rgx-similar": [("crates/core/flags/parse.rs", '"similar flags that are available: {list}"', '"các tùy chọn tương tự: {list}"')],
    "rgx-tofu": [("crates/ignore/src/default_types.rs", '"terraform.rc", "*.tfrc", "*.terraform.lock.hcl",',
                  '"terraform.rc", "*.tfrc", "*.terraform.lock.hcl", "*.tofu",')],
    "rgx-features": [("crates/core/flags/doc/version.rs", '"features:{}"', '"tính năng:{}"')],
}

for task, edits in EDITS.items():
    files = {}
    for rel, old, new in edits:
        src = files.get(rel) or open(os.path.join(RG, rel), encoding="utf8", newline="").read()
        old_n = old.replace("\n", "\r\n") if "\r\n" in src else old
        new_n = new.replace("\n", "\r\n") if "\r\n" in src else new
        assert src.count(old_n) == 1, f"{task}: {rel}: expected one match of {old!r}, found {src.count(old_n)}"
        files[rel] = src.replace(old_n, new_n)
    for rel, text in files.items():
        out = os.path.join(HERE, task, "solution", rel)
        os.makedirs(os.path.dirname(out), exist_ok=True)
        open(out, "w", encoding="utf8", newline="").write(text)
    print("ok", task)
