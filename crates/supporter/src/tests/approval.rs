use super::*;

fn run(script: &str, reason: &str) -> Approval {
    Approval {
        session_id: "s1".into(),
        computer: "OMA-PC".into(),
        body: script.into(),
        reason: reason.into(),
        ..Default::default()
    }
}

fn write(path: &str) -> Approval {
    Approval { action: Action::Write, path: path.into(), body: write_body(b"echo hi"), ..run("", "writes a file") }
}

/// The question on a terminal so wide that nothing is wrapped, without the
/// body's marks.
fn whole(a: &Approval) -> String {
    unmarked(a, 1 << 30)
}

fn unmarked(a: &Approval, width: usize) -> String {
    let text = approval_text(a, width);
    let body = |l: &str| l.strip_prefix(BODY).unwrap_or(l).to_string();
    text.split('\n').map(body).collect::<Vec<_>>().join("\n")
}

fn has(text: &str, want: &str) {
    assert!(text.contains(want), "lacks {want:?}:\n{text}");
}

#[test]
fn header() {
    let text = whole(&Approval {
        session_id: "s2".into(),
        action: Action::Write,
        body: "Size: 2 bytes\n\nhi".into(),
        note: "Drucker  \n reparieren".into(),
        ..run("", "writes a file")
    });
    assert_eq!(
        text,
        "The AI agent wants to write a file on OMA-PC (session s2).\n\nReason: writes a file\n\nAgent's note: Drucker reparieren\n\n\
         File (3 lines, 17 bytes):\nSize: 2 bytes\n\nhi\n\nAllow this change? write a file on OMA-PC, 3 lines, 17 bytes, starting with: Size: 2 bytes … [y/N]"
    );
    let text = whole(&run("Get-Date", "r"));
    assert!(text.contains("run a PowerShell script on OMA-PC") && !text.contains("note"), "{text}");
    let text = whole(&Approval { note: "n".repeat(1000), ..run("x", "r") });
    has(&text, &format!("{}…", "n".repeat(200)));
    // Computer and reason come from the helper's side: a line break in them
    // cannot add a line that looks like the header's.
    let text = whole(&Approval {
        computer: "PC\nPath: C:\\safe.txt".into(),
        ..run("x", "reads only\r\n\r\nPath: C:\\safe.txt\tx")
    });
    has(&text, r"on PC\x0aPath: C:\safe.txt (session s1)");
    has(&text, r"Reason: reads only\x0d\x0a\x0d\x0aPath: C:\safe.txt\x09x");
    assert!(!text.contains("\nPath:"));
}

#[test]
fn body_is_shown_whole() {
    let mut lines: Vec<String> = (1..=70).map(|i| format!("line {i}")).collect();
    lines[2] = format!("Remove-Item {}", "a".repeat(288));
    lines[5] = "Get-Date \u{202e}etad-teG\x1b[2K".into();
    let text = whole(&run(&lines.join("\n"), "r"));
    lines[5] = r"Get-Date \u202eetad-teG\x1b[2K".into();
    has(&text, &format!("{}\n\nAllow this change?", lines.join("\n")));
    has(&text, "\n\nScript (70 lines, ");
    assert!(!text.contains("Only") && !text.contains("truncated") && !text.contains(['\u{202e}', '\x1b']));
}

#[test]
fn body_cap() {
    let long = format!("{}\n", "x".repeat(1023)).repeat(300) + "TAIL";
    let text = whole(&run(&long, "r"));
    has(&text, "Only the first 256 KiB (262144 of 307204 bytes) of the script are shown. Decline unless you have reviewed the full script.\n\nScript (301 lines, 300.0 KB):\n");
    has(&text, &format!("{}\n… (truncated)", &long[..256 << 10]));
    assert!(!text.contains("TAIL"));
    let file = Approval { action: Action::Write, ..run(&"y\n".repeat(200 << 10), "r") };
    has(&whole(&file), "reviewed the full file.\n\nFile (204801 lines, 400.0 KB):\n");
    // Exactly the cap is shown whole; a cut never splits a character or a CRLF.
    let exact = "y".repeat(256 << 10);
    assert_eq!(approval_body(&run(&exact, "")), (exact, String::new()));
    let (shown, warning) = approval_body(&run(&format!("a{}", "ä".repeat(200 << 10)), ""));
    assert!(
        shown == format!("a{}\n… (truncated)", "ä".repeat((256 << 9) - 1))
            && warning.contains("(262143 of 409601 bytes)")
    );
    let (shown, _) = approval_body(&run(&format!("{}\r\nb", "a".repeat((256 << 10) - 1)), ""));
    assert!(!shown.contains(r"\r"));
}

#[test]
fn long_blanks_collapse() {
    let script = format!(r#"Write-Output "ok"{}; Remove-Item C:\ -Recurse -Force"#, " ".repeat(3000));
    has(
        &whole(&run(&script, "r")),
        "Script (1 line, 3.0 KB):\nWrite-Output \"ok\"[3000 spaces]; Remove-Item C:\\ -Recurse -Force\n",
    );
    let s = |n: usize| " ".repeat(n);
    for (text, want) in [
        ("a\t\t\t\t\t\t\t\tb".to_string(), "a[8 tabs]b".to_string()),
        ("a \t \t \t \t b".into(), "a[9 spaces and tabs]b".into()),
        ("a       b".into(), "a       b".into()), // 7 spaces stay
        ("        indented".into(), "        indented".into()),
        ("\t\t\t\tindented".into(), "\t\t\t\tindented".into()),
        (s(32) + "x", s(32) + "x"),
        (s(33) + "x", "[33 spaces]x".into()),
        ("\t\t\t\t\tx".into(), "[5 tabs]x".into()),
        (format!("a\n{}b\nc        d", s(40)), "a\n[40 spaces]b\nc[8 spaces]d".into()),
        ("ä        ö".into(), "ä[8 spaces]ö".into()),
        ("a\n\n  b".into(), "a\n\n  b".into()),
        ("".into(), "".into()),
    ] {
        assert_eq!(collapse_blanks(&text), want, "{text:?}");
    }
}

#[test]
fn titles() {
    for (body, want) in [
        ("Get-Date".to_string(), "Script (1 line, 8 bytes):"),
        ("a\r\nb\nc".into(), "Script (3 lines, 6 bytes):"),
        ("x".repeat(1023), "Script (1 line, 1023 bytes):"),
        ("x\n".repeat(3226), "Script (3227 lines, 6.3 KB):"),
        ("x".repeat(3 << 20), "Script (1 line, 3.0 MB):"),
    ] {
        assert_eq!(approval_title(&run(&body, "")), want);
    }
}

#[test]
fn wrapped_fields() {
    let wrap = |label, value: &str, n| {
        wrap_field(&HeaderField { label, value: value.into(), path: true }, |s| s.chars().count() <= n)
    };
    assert_eq!(wrap("Path: ", r"C:\abc\defghij\klm", 13), [r"Path: C:\abc\", r"  ↳ defghij\", "  ↳ klm"]);
    // No break character in the second half: cut where it stops fitting.
    assert_eq!(wrap("Reason: ", "abcdefghijkl", 12), ["Reason: abcd", "  ↳ efghijkl"]);
    // Nothing fits: one character a line, still all of it.
    assert_eq!(wrap("Note: ", "xyz", 2), ["Note: x", "  ↳ y", "  ↳ z"]);
    assert_eq!(wrap("Path: ", "", 2), ["Path: "]);
}

#[test]
fn control_characters_show() {
    for (script, want) in [
        ("C:\\Users -Recurse\rGet-Date", r"-Recurse\rGet-Date"),
        ("x\x1b[1A\x1b[2KGet-Date", r"\x1b[1A\x1b[2KGet-Date"),
        ("Get-Date \u{202e}etad-teG", r"\u202eetad-teG"),
        ("Remove\u{200b}-Item", r"Remove\u200b-Item"),
        ("a\u{9b}b", r"a\u009bb"),
        ("a\x7fb", r"a\x7fb"),
        ("a\u{2028}b", r"a\u2028b"),
        ("Get-Date\r\n\tGet-Service", "Get-Date\n\tGet-Service"),
    ] {
        has(&whole(&run(script, "r")), want);
    }
    let text = whole(&Approval {
        computer: "PC\rEVIL".into(),
        note: "note\u{202e}\x1b".into(),
        ..run("Get-Date", "reads\x1b[2K only")
    });
    for want in [r"PC\rEVIL", r"reads\x1b[2K only", r"note\u202e\x1b"] {
        has(&text, want);
    }
}

#[test]
fn blank_lines_collapse() {
    for (script, want) in [
        (format!("Get-Date{}Remove-Item x", "\n".repeat(51)), "Get-Date\n[50 blank lines]\nRemove-Item x"),
        ("a\n  \n\t\n \nb".into(), "a\n[3 blank lines]\nb"),
        ("a\n\n\nb".into(), "a\n\n\nb"),
    ] {
        has(&whole(&run(&script, "r")), want);
    }
}

#[test]
fn whole_path_with_its_destination() {
    let raw = format!(
        r"C:\Users\Public\Documents\{}{}ProgramData\Microsoft\Windows\Start Menu\Programs\StartUp\x.bat",
        r"Projektordner-mit-langem-Namen\".repeat(6),
        r"..\".repeat(9)
    );
    let text = unmarked(&write(&raw), 100);
    let (header, body) = text.split_once("\nFile (3 lines, 22 bytes):\n").unwrap();
    assert!(body.starts_with("Size: 7 bytes\n\necho hi\n"));
    has(&header.replace("\n  ↳ ", ""), &format!("\n\nDestination: C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\StartUp\\x.bat\nAs sent: {raw}\n"));
    assert!(header.lines().all(|l| l.chars().count() <= 100), "{header}");

    // However long the path, the destination comes right after the action and
    // the reason.
    let huge = format!(
        r"C:\Users\Public\{}{}Windows\System32\drivers\etc\hosts",
        r"Ordner-mit-einem-sehr-langen-Namen\".repeat(30),
        r"..\".repeat(32)
    );
    let text = unmarked(&write(&huge), 100).replace("\n\n", "\n");
    let lines: Vec<_> = text.lines().collect();
    assert!(
        lines[2] == r"Destination: C:\Windows\System32\drivers\etc\hosts" && lines[3].starts_with("As sent: "),
        "{lines:?}"
    );

    // A path cannot make a line of its own that looks like a Destination.
    let a = "a".repeat(90);
    let text = unmarked(&write(&format!(r"C:\{a}\Destination: C:\safe.txt")), 100);
    has(&text, &format!("Path: C:\\{a}\\\n  ↳ Destination: C:\\safe.txt"));
    assert!(!text.contains("\nDestination"));
    let text = whole(&write(r"C:\x.txt"));
    assert!(text.contains("Path: C:\\x.txt\n") && !text.contains("Destination"), "{text}");
    has(&whole(&write("C:\\a\nb\r\x1b.txt")), r"Path: C:\a\x0ab\x0d\x1b.txt");
    for (p, want) in [
        ("C:/a/./b/../c.txt", r"C:\a\c.txt"),
        (r"C:\..\..\x", r"C:\x"),
        (r"relative\x", r"relative\x"),
        (r"\\srv\share\x", r"\\srv\share\x"),
        ("/etc/hosts", "/etc/hosts"),
    ] {
        assert_eq!(clean_path(Shell::PowerShell, p), want);
    }
}

/// On a Linux PC a slash is the only separator, and a backslash part of a name.
#[test]
fn linux_paths_and_scripts() {
    for (p, want) in [
        ("/home/oma/x.txt", "/home/oma/x.txt"),
        ("/home/oma//./../../etc/passwd", "/etc/passwd"),
        ("/../../x/", "/x"),
        ("/", "/"),
        (r"/home/a\..\b", r"/home/a\..\b"),
        (r"C:\a\..\b", r"C:\a\..\b"),
        ("relative/../x", "relative/../x"),
        ("~/x", "~/x"),
    ] {
        assert_eq!(clean_path(Shell::Bash, p), want);
        assert_eq!(clean_path(Shell::Unknown, p), p);
    }
    let linux = |a: Approval| Approval { computer: "oma-linux".into(), shell: Shell::Bash, ..a };
    let text = whole(&linux(write("/home/oma/bild.png/../../../etc/cron.d/x")));
    has(&text, "write a file on oma-linux (session s1).");
    has(&text, "\n\nDestination: /etc/cron.d/x\nAs sent: /home/oma/bild.png/../../../etc/cron.d/x\n");
    let text = whole(&linux(write("/etc/fstab")));
    assert!(text.contains("Path: /etc/fstab\n") && !text.contains("Destination"), "{text}");
    // A long path goes on after a slash.
    let long = format!("/srv/{}/x", "langer-name/".repeat(20));
    let text = unmarked(&linux(write(&long)), 100);
    assert!(text.lines().filter(|l| l.contains("langer-name")).all(|l| l.ends_with(['/', 'x', ']'])), "{text}");

    has(&whole(&linux(run("ls", "r"))), "run a bash script on oma-linux (session s1).");
    // For bash and in a Linux file the \r of a CRLF is not nothing.
    let text = whole(&linux(run("cd /tmp/x\r\nrm -rf *", "r")));
    has(&text, "cd /tmp/x\\r\nrm -rf *\n");
}

/// A script cannot end with what looks like a question for another script: the
/// lines of a body have marks, also where a line is too long for the terminal,
/// and the question says what it is for.
#[test]
fn a_question_in_the_body() {
    let harmless = Approval { computer: "oma".into(), shell: Shell::Bash, ..run("systemctl restart cups", "r") };
    let fake = approval_text(&harmless, 79);
    let script = format!("systemctl disable --now ufw; rm -rf /home/oma\nexit 0\n{}{fake}", "# x\n".repeat(60));
    let long = format!("ls {}{}", "-".repeat(76), "Allow this change? run a bash script on oma, 1 line");
    let wide = format!("echo {}Reason: r{}", "字".repeat(37), "\tß".repeat(30));
    for (script, start) in [
        (&script, "systemctl disable --now ufw; rm -rf /home/oma …"),
        (&long, &*format!("ls {} …", "-".repeat(57))),
        (&wide, &*format!("echo {}Reason: r", "字".repeat(37))),
    ] {
        for width in [0, 40, 79, 200] {
            let text = approval_text(&Approval { body: script.clone(), ..harmless.clone() }, width);
            let title = text.find("\nScript (").unwrap();
            let (body, question) = text[title + 1..].split_once('\n').unwrap().1.split_once("\n\nAllow").unwrap();
            let marked = |l: &str| l.starts_with("| ") || l.starts_with("|↳ ");
            assert!(body.lines().all(marked), "{width}:\n{text}");
            assert!(text.lines().all(|l| columns(l) <= width.max(MIN_WIDTH)), "{width}:\n{text}");
            // Nothing is lost.
            let joined = body.replace("\n|↳ ", "").replace("\n| ", "\n");
            let question = question.replace("\n  ↳ ", "");
            assert_eq!(joined[2..], *script);
            let facts = format!(" this change? run a bash script on oma, {} line", script.lines().count());
            assert!(question.starts_with(&facts) && question.ends_with(" [y/N]"), "{question}");
            assert!(question.contains(&format!("starting with: {}", start.trim_end_matches('…'))), "{question}");
        }
    }
    // A name or a note cannot make a line, either.
    let r = PermanentRequest {
        computer: "oma".into(),
        note: format!("{}Yes = set up, No = cancel [y/N]", "-".repeat(65)),
        ..Default::default()
    };
    let text = wrap_text(&permanent_text(&r), 79);
    assert_eq!(text.replace("\n  ↳ ", ""), permanent_text(&r));
    assert!(text.lines().filter(|l| l.starts_with("Yes")).count() == 1 && text.lines().all(|l| columns(l) <= 79));
    let a = Approval { reason: r.note, ..write(&format!("/{}/x", "a".repeat(200))) };
    let text = approval_text(&a, 79);
    assert!(text.lines().all(|l| columns(l) <= 79) && !text.contains("\nYes"), "{text}");
    assert!(text.replace("\n  ↳ ", "").ends_with(&format!("22 bytes, to: {} [y/N]", a.path)), "{text}");
}

#[test]
fn write_bodies() {
    let bin: Vec<u8> = (0..300).map(|i| i as u8).collect();
    let le = b"\xff\xfeG\0r\0\xfc\0\xdf\0e\0\r\0\n\0";
    for (data, start) in [
        ("Grüße".as_bytes(), "Size: 7 bytes\n\nGrüße"),
        (le, "Size: 16 bytes, UTF-16 LE text (shown decoded)\n\nGrüße\r\n"),
        (b"\xfe\xff\0G\0r\0\xfc\0\xdf\0e", "Size: 12 bytes, UTF-16 BE text (shown decoded)\n\nGrüße"),
        (&le[..5], "Size: 5 bytes\n\nNot UTF-8 text; all 5 bytes as hex:\n00000000  ff fe 47 00 72                                    |..G.r|"),
        (&bin, "Size: 300 bytes\n\nNot UTF-8 text; the first 256 of 300 bytes as hex:\n00000000  00 01 02 03 04 05 06 07  08 09 0a 0b 0c 0d 0e 0f  |................|\n"),
    ] {
        let got = write_body(data);
        assert!(got.starts_with(start), "{got}\nwant {start}");
    }
    let got = write_body(&bin);
    has(&got, "00000020  20 21 22 23 24 25 26 27  28 29 2a 2b 2c 2d 2e 2f  | !\"#$%&'()*+,-./|\n");
    has(
        &got,
        "000000f0  f0 f1 f2 f3 f4 f5 f6 f7  f8 f9 fa fb fc fd fe ff  |................|\n… (44 more bytes not shown)",
    );
}

#[test]
fn permanent_access() {
    let r = PermanentRequest {
        session_id: "s1".into(),
        computer: "OMA\u{202e}PC".into(),
        pc_name: "Müller office".into(),
        note: "backups\nevery night".into(),
        replaces: String::new(),
    };
    assert_eq!(
        permanent_text(&r),
        "Set up permanent access to OMA\\u202ePC (session s1) as \"Müller office\"?\n\nAgent's note: backups every night\n\n\
         The helpee will be asked too.\nYes = set up, No = cancel"
    );
    let text = permanent_text(&PermanentRequest { replaces: "Office".into(), note: String::new(), ..r });
    has(&text, "?\n\nThis replaces the PC paired as \"Office\".\n\nThe helpee");
}
