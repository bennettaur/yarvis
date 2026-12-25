use super::*;

/// `~` in `expected` stands for a blanked character.
#[track_caller]
fn blanks(path: &str, text: &str, expected: &str) {
    let blanked = blank_comments(path, text).expect("scanned");
    assert_eq!(blanked, expected.replace('~', " "));
    assert_eq!(blanked.lines().count(), text.lines().count());
}

#[track_caller]
fn keeps(path: &str, text: &str) {
    blanks(path, text, text);
}

#[track_caller]
fn gives_up(path: &str, text: &str) {
    assert_eq!(blank_comments(path, text), None);
}

#[test]
fn blanks_keep_every_line_break_and_column() {
    blanks(
        "a.rs",
        "let a = 1; // é one\r\n/* two\n   lines */ let b;\n",
        "let a = 1; ~~~~~~~~\n~~~~~~\n~~~~~~~~~~~ let b;\n"
            .replacen('\n', "\r\n", 1)
            .as_str(),
    );
}

#[test]
fn what_looks_like_a_comment_in_a_string_stays() {
    for path in [
        "a.rs", "a.go", "a.java", "a.kt", "a.swift", "a.ts", "a.tsx", "a.c", "a.py",
    ] {
        keeps(path, "x = \"http://a /* b */ # \\\" // c\"\n");
    }
    for path in ["a.ts", "a.js", "a.py"] {
        keeps(path, "x = 'http://a /* b */ # \\' // c'\n");
    }
}

#[test]
fn rust_raw_strings_lifetimes_and_nested_comments() {
    keeps(
        "a.rs",
        "let a = r#\"a \" // b\"#; let b = br\"\\\"; let r#type = 1;\n",
    );
    blanks(
        "a.rs",
        "fn f<'a>(x: &'a str) -> char { '\"' } // c\n",
        "fn f<'a>(x: &'a str) -> char { '\"' } ~~~~\n",
    );
    blanks("a.rs", "let q = '\\''; // c\n", "let q = '\\''; ~~~~\n");
    blanks("a.rs", "/* a /* b */ c */ x\n", "~~~~~~~~~~~~~~~~~ x\n");
    blanks("a.go", "/* a /* b */ c\n", "~~~~~~~~~~~~ c\n");
}

#[test]
fn template_literals_hold_code_and_code_holds_comments() {
    blanks(
        "a.ts",
        "const a = `// ${ f({ b: `/* ${c} */` }) /* d */ } // e`; // f\n",
        "const a = `// ${ f({ b: `/* ${c} */` }) ~~~~~~~ } // e`; ~~~~\n",
    );
}

#[test]
fn javascript_regular_expressions_and_division() {
    keeps("a.ts", "const a = /[/*]'\\/\"/.test(b);\n");
    keeps("a.ts", "if (a) /\"/.test(b); return /'/;\n");
    blanks(
        "a.ts",
        "a = (b + c) / 2; // d '\n",
        "a = (b + c) / 2; ~~~~~~\n",
    );
    blanks(
        "a.ts",
        "a = b! / c / 2; // it's\n",
        "a = b! / c / 2; ~~~~~~~\n",
    );
    blanks("a.ts", "a.in / 2; // it's\n", "a.in / 2; ~~~~~~~\n");
    // A block or an object before it: telling which needs a parser.
    gives_up("a.ts", "if (a) {}\n/'/.test(b); // c\n");
}

#[test]
fn jsx_text_is_not_code() {
    blanks(
        "a.tsx",
        "const a = <A b=\"//\" c={d /* e */}>Don't // f {/* g */}<B/></A>; // h\n",
        "const a = <A b=\"//\" c={d ~~~~~~~}>Don't // f {~~~~~~~}<B/></A>; ~~~~\n",
    );
    blanks(
        "a.tsx",
        "const f = <T,>(a: T) => a < b; // it's\nuseState<A>(); // c\n",
        "const f = <T,>(a: T) => a < b; ~~~~~~~\nuseState<A>(); ~~~~\n",
    );
    // A cast, not an element.
    blanks(
        "a.ts",
        "const a = <string>b; // c\n",
        "const a = <string>b; ~~~~\n",
    );
}

#[test]
fn text_the_program_reads_stays() {
    blanks(
        "a.py",
        "def f():\n    \"\"\"Adds # one.\n    \"\"\"\n    return 1  # one\n",
        "def f():\n    \"\"\"Adds # one.\n    \"\"\"\n    return 1  ~~~~~\n",
    );
    blanks(
        "a.rs",
        "/// Adds one.\nfn f() {} // c\n",
        "~~~~~~~~~~~~~\nfn f() {} ~~~~\n",
    );
    for derived in ["clap::Parser", "JsonSchema"] {
        let text = |comment: &str| {
            format!(
                "//! a\n#[derive({derived})]\nstruct A {{\n    /// Adds one.\n    b: u8, {comment}\n}}\n"
            )
        };
        blanks("a.rs", &text("// c"), &text("~~~~"));
    }
}

#[test]
fn python_format_strings_hold_code() {
    blanks(
        "a.py",
        "a = f\"{b[\"#\"]:'>#{w}} {{\" # it's\n",
        "a = f\"{b[\"#\"]:'>#{w}} {{\" ~~~~~~\n",
    );
}

#[test]
fn kotlin_swift_and_java_long_strings() {
    keeps(
        "a.kt",
        "val a = \"\"\"// \\\"\"\"\"\nval b = \"${c(\"//\")} //\"\n",
    );
    keeps("a.kt", "fun `it's // here`() {}\n");
    keeps(
        "a.swift",
        "let a = #\"\\\" // \"#; let b = \"\\(c(\"//\")) //\"\n",
    );
    keeps("a.java", "var a = \"\"\"\n  // \" \\\"\"\"\n  \"\"\";\n");
    gives_up("a.swift", "let a = /\"/ // b\n");
}

#[test]
fn css_addresses_hold_slashes() {
    blanks(
        "a.scss",
        "a { b: url(//c.d/*.png); } // it's\n",
        "a { b: url(//c.d/*.png); } ~~~~~~~\n",
    );
    keeps("a.css", "a { b: c; } // not a comment here\n");
}

#[test]
fn what_a_compiler_reads_in_a_comment_stays() {
    keeps("a.go", "//go:build linux\n//export f\n");
    gives_up("a.go", "// int f() { return 1; }\nimport \"C\"\n");
    gives_up("a.go", "import (\n\t// int f() { return 1; }\n\t\"C\"\n)\n");
    gives_up("a.go", "func Example() {\n\tf()\n\t// Output: 1\n}\n");
    gives_up("a.java", &["// \\", "u000a f();\n"].concat());
    gives_up("a.c", "// a \\\nf();\n");
}

#[test]
fn anything_uncertain_leaves_the_file_alone() {
    gives_up("a.rs", "let a = \"b; // c\n");
    gives_up("a.rs", "/* a\n");
    gives_up("a.ts", "a = 'b\nc(); // d\n");
    gives_up("a.ts", "f(a]; // b\n");
    gives_up("a.sql", "select 1 -- a\n");
    gives_up("Makefile", "# a\n");
    gives_up("a.cpp", "auto a = R\"x(// )x\";\n");
    gives_up("a.ts", &"(`${".repeat(5_000));
    gives_up("a.tsx", &"<a>".repeat(5_000));
}

/// Each would have the scanner blank live code, or read the rest of the file wrong.
#[test]
fn nasty_input_leaves_the_file_alone() {
    let cases = [
        // Line ends that aren't one to every reader.
        ("a.ts", "a(); // b\rc();\n"),
        ("a.py", "a() # b\rc()\n"),
        ("a.js", "a(); // b\u{2028}c();\n"),
        ("a.js", "a(); // b\u{2029}c();\n"),
        // Comments to a browser's script.
        ("a.js", "a <!-- /* b\nc(); /* d */\n"),
        ("a.js", "/* a\n*/ --> /* b\nc(); /* d */\n"),
        // A mark split over two lines, or with a trigraph.
        ("a.c", "/\\\n/ a\n\"/*\"; b();\n"),
        ("a.c", "/* a *\\\n/ b(); /* c */\n"),
        ("a.c", "// a ??/\nb();\n"),
        ("a.c", "#include <sys//a.h>\n"),
        ("a.cpp", "a = LR\"b(\" /* )b\"; c(); // */\n"),
        // A regular expression, a division, or either.
        ("a.swift", "let a = try /\"/; b(\"// c\"); d()\n"),
        ("a.swift", "a /\"/; b(\"// c\"); d()\n"),
        ("a.swift", "let a = ##/\"/##; b(\"// c\"); d()\n"),
        (
            "a.ts",
            "if (a) {}\n!/\"/.test(b) + \"/* c\"; d(); /* e */\n",
        ),
        (
            "a.js",
            "let of = 1; a = of / \"/\" + \"/* b\"; c(); /* d */\n",
        ),
        (
            "a.js",
            "return\u{a0}/\"/.test(a) + \"/* b\"; c(); /* d */\n",
        ),
        ("a.js", "a \u{b} / 2; // b\n"),
        ("a.ts", "a = b\n/\"/.test(c) + \"/* d\"; e(); /* f */\n"),
        ("a.ts", "a\n++/\"/.b; c(\"/* d\"); e(); /* f */\n"),
        ("a.ts", "a = b ! / \"/\" + \"/* c\"; d(); /* e */\n"),
        ("a.ts", "a = b/**/! / \"/\" + \"/* c\"; d(); /* e */\n"),
        ("a.js", "#! /* a\nb(); /* c */\n"),
        // An element or a type parameter.
        ("a.tsx", "a = < b>/* c */</b> / 2;\n"),
        ("a.tsx", "a = <b extends>/* c */</b> / 2;\n"),
        // An element's type arguments, and one after a block.
        (
            "a.tsx",
            "a = <p><A<B>>b</A>/* c */</p>;\n// </i>></j></k>\n",
        ),
        ("a.tsx", "function f() {}\n<a>/* b */</a>; c / d;\n"),
        ("a.py", "# coding: utf-7\na() # b\n"),
        (
            "a.py",
            "#!/usr/bin/python\n# -*- coding=latin-1 -*-\na() # b\n",
        ),
        ("a.cpp", "a = R\\\n\"b(\" /* )b\"; c(); // */\n"),
        ("a.cpp", "a = u8R\\\n\"b(\" /* )b\"; c(); // */\n"),
        ("a.swift", "a = #\"\"\"#; b(); c = #\"\"\"#\n"),
        ("a.rs", "a!{'r\"\\\" // \"} b(); {\n}\n"),
        ("a.rs", "a!{'r#\"\\\"# // \"#} b(); {\n}\n"),
        ("a.css", "a { b: u\\72l(/*c.d); e: f; /* g */) }\n"),
        // Python takes a backslash before a line end only.
        ("a.py", "a = \\é + 1 # b\n"),
        (
            "a.py",
            "a = f\"\"\"{b # }\"\"\" + '''\n}\"\"\" + '''c''' + '''d # e'''\n",
        ),
        (
            "a.kt",
            "a = $$\"\"\"${ /* \"\"\" + b() + \"*/ }\" // \"\"\"\n",
        ),
        ("a.scss", "a { b: http://c.d/e;\n}\n"),
        ("a.scss", "a { b: url(#{c(\")\")}\"//d\");\n}\n"),
        ("a.scss", ".a\\\"b { c: \"//d\"; }\n"),
        ("a.less", "@a: `\"//b\"`;\n"),
        // Nobody taught it the language, or it can't be read without a parser.
        ("a.rb", "a = %w[\n#{b}\n]\n# c\n"),
        ("a.zig", "// a\n"),
    ];
    let scanned: Vec<_> = cases
        .iter()
        .filter(|(path, text)| blank_comments(path, text).is_some())
        .collect();
    assert!(scanned.is_empty(), "{scanned:#?}");
}

#[test]
fn near_misses_are_still_scanned() {
    let cases = [
        ("a.ts", "if (a)\n!/\"/.test(b); // c\n", "// c"),
        (
            "a.ts",
            "for await (const a of b) /\"/.test(a); // c\n",
            "// c",
        ),
        ("a.js", "a.\n if (b) / \"/*\"; // c\n", "// c"),
        ("a.js", "break\n/\"/.test(a); // c\n", "// c"),
        ("a.ts", "a++; b /\nc; // d\n", "// d"),
        ("a.ts", "if (a !== b) c(); // d\n", "// d"),
        ("a.py", "# coding: UTF-8\n", "# coding: UTF-8"),
        ("a.rs", "a::<'b>(\"c\"); // d\n", "// d"),
        ("a.swift", "a = b / c; a /= d // e\n", "// e"),
        ("a.py", "f\"\\{a[\"#\"]}\" # b\n", "# b"),
        ("a.scss", "a { b: \"#{c(\"//d\")}\"; } // e\n", "// e"),
    ];
    let wrong: Vec<_> = cases
        .iter()
        .map(|(path, text, comment)| {
            let expected = text.replace(comment, &" ".repeat(comment.len()));
            (blank_comments(path, text), Some(expected))
        })
        .filter(|(got, expected)| got != expected)
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Counting the run again at each `#` takes minutes.
#[test]
fn a_long_run_of_hashes_is_passed_once() {
    let text = format!("{}\n", "#".repeat(100_000));
    let start = std::time::Instant::now();
    keeps("a.swift", &text);
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn a_scan_that_panics_gives_up() {
    assert_eq!(unless_it_panics(|| panic!("a bug")), None);
}

/// This repo's own source, for what nobody thought to put in the tables above.
#[test]
fn only_blanks_change_in_this_repos_own_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let mut folders = vec![
        root.join("server/crates"),
        root.join("src"),
        root.join("apps"),
        root.join("extension"),
        root.join("scripts"),
    ];
    let mut scanned = 0;
    let mut given_up = Vec::new();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            let built = ["node_modules", "target", "build"].map(std::ffi::OsStr::new);
            if kind.is_dir() && !built.contains(&&*entry.file_name()) {
                folders.push(path);
                continue;
            }
            let name = path.to_string_lossy().into_owned();
            if !kind.is_file() || lang_of(&name).is_none() {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Some(blanked) = blank_comments(&name, &text) else {
                given_up.push(name);
                continue;
            };
            scanned += 1;
            assert_eq!(blanked.lines().count(), text.lines().count(), "{name}");
            assert_eq!(blanked.chars().count(), text.chars().count(), "{name}");
            let kept = text.chars().zip(blanked.chars());
            let changed = kept
                .filter(|(was, is)| was != is)
                .find(|(was, is)| *is != ' ' || *was == '\n');
            assert_eq!(changed, None, "{name}");
        }
    }
    assert!(scanned > 1000, "{scanned}");
    // Giving up is safe, but on many files it leaves the blind reader their comments.
    assert!(given_up.len() * 10 < scanned, "{given_up:?}");
}
