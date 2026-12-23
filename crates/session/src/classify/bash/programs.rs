//! The small languages of awk and sed. Both can write files and run commands.

type Result<T = ()> = super::Result<T>;

/// Goes past the rest of a regular expression in `s`, from `at` to after the
/// next `end`. An `end` in brackets is refused: not every version agrees on
/// what it is there.
fn skip_regex(s: &[char], mut at: usize, end: char) -> Result<usize> {
    let mut bracket = None;
    loop {
        let c = *s.get(at).ok_or("a regular expression is not closed")?;
        match c {
            '\n' => return Err("a regular expression over several lines is not understood".into()),
            '\\' if bracket.is_none() => {
                if s.get(at + 1).is_none_or(|c| *c == '\n') {
                    return Err("a regular expression is not closed".into());
                }
                at += 2;
                continue;
            }
            // Not every version knows it as special in brackets.
            '\\' if s.get(at + 1).is_some_and(|c| *c == end || *c == ']' || *c == '\\') => {
                return Err("this regular expression is not understood".into())
            }
            _ if c == end => {
                if bracket.is_some() {
                    return Err(format!("{end:?} in brackets is not understood"));
                }
                return Ok(at + 1);
            }
            '[' => match bracket {
                None => {
                    bracket = Some(at);
                    // A ] first (after a ^) is one of the characters.
                    if s.get(at + 1) == Some(&'^') {
                        at += 1;
                    }
                    if s.get(at + 1) == Some(&']') {
                        at += 1;
                    }
                }
                // [:alpha:] in brackets.
                Some(_) if matches!(s.get(at + 1), Some(':' | '.' | '=')) => {
                    let len = s[at..].iter().position(|c| *c == ']').ok_or("a regular expression is not closed")?;
                    if s[at + 2..at + len].iter().any(|c| !c.is_ascii_alphabetic() && !":.=".contains(*c)) {
                        return Err("this regular expression is not understood".into());
                    }
                    at += len;
                }
                Some(_) => {}
            },
            ']' => bracket = None,
            _ => {}
        }
        at += 1;
    }
}

// --- sed ---

/// Whether a script for sed only edits what it prints: of its commands only
/// those that write no file and run nothing, in the forms every version of sed
/// reads alike.
pub fn sed_only_edits(script: &str) -> Result {
    let s: Vec<char> = script.chars().collect();
    let mut at = 0;
    let skip = |at: &mut usize, chars: &str| {
        while s.get(*at).is_some_and(|c| chars.contains(*c)) {
            *at += 1;
        }
    };
    loop {
        skip(&mut at, " \t\n;");
        if at >= s.len() {
            return Ok(());
        }
        // Up to two addresses.
        address(&s, &mut at)?;
        skip(&mut at, " \t");
        if s.get(at) == Some(&',') {
            at += 1;
            skip(&mut at, " \t");
            if matches!(s.get(at), Some('+' | '~')) {
                at += 1;
            }
            address(&s, &mut at)?;
        }
        skip(&mut at, " \t!");
        let command = *s.get(at).ok_or("its script ends too early")?;
        at += 1;
        match command {
            '{' => continue,
            '}' | '=' | 'd' | 'D' | 'g' | 'G' | 'h' | 'H' | 'l' | 'n' | 'N' | 'p' | 'P' | 'x' => {}
            'q' | 'Q' => {
                skip(&mut at, " ");
                skip(&mut at, "0123456789");
            }
            's' | 'y' => {
                let end = *s.get(at).ok_or("its script ends too early")?;
                if end.is_alphanumeric() || end.is_whitespace() || end == '\\' || !end.is_ascii() {
                    return Err(format!("{command} in its script is not understood"));
                }
                at = skip_regex(&s, at + 1, end)?;
                loop {
                    let c = *s.get(at).ok_or("its script ends too early")?;
                    at += 1;
                    match c {
                        '\\' if s.get(at).is_some_and(|c| *c != '\n') => at += 1,
                        '\\' | '\n' => return Err("a replacement over several lines is not understood".into()),
                        _ if c == end => break,
                        _ => {}
                    }
                }
                if command == 's' {
                    // Not e, which runs the result, nor w, which writes it.
                    skip(&mut at, "gpiI0123456789");
                }
            }
            _ => return Err(format!("the command {command:?} in its script is not known to be read-only")),
        }
        skip(&mut at, " \t");
        match s.get(at) {
            None | Some(';' | '\n' | '}') => {}
            Some(c) => return Err(format!("{c:?} in its script is not known to be read-only")),
        }
    }
}

/// Goes past an address, if there is one.
fn address(s: &[char], at: &mut usize) -> Result {
    let number = |at: &mut usize| {
        while s.get(*at).is_some_and(char::is_ascii_digit) {
            *at += 1;
        }
    };
    match s.get(*at) {
        Some('$') => *at += 1,
        Some('0'..='9') => {
            number(at);
            if s.get(*at) == Some(&'~') {
                *at += 1;
                number(at);
            }
        }
        Some('/') => {
            *at = skip_regex(s, *at + 1, '/')?;
            if s.get(*at) == Some(&'I') {
                *at += 1;
            }
        }
        _ => {}
    }
    Ok(())
}

// --- awk ---

/// What came last, which decides what a `/` is.
#[derive(Clone, Copy, PartialEq)]
enum Before {
    /// Something with a value: it divides.
    Value,
    /// An operator or the start of a statement: a regular expression begins.
    Other,
    /// Not every version agrees.
    Unclear,
}

/// Whether a program for awk only computes and prints to stdout.
pub fn awk_only_computes(program: &str) -> Result {
    const KEYWORDS: &[&str] = &[
        "BEGIN", "END", "if", "else", "while", "for", "do", "break", "continue", "next", "exit", "return", "in",
        "delete", "print", "printf",
    ];
    const FUNCTIONS: &[&str] = &[
        "length", "substr", "index", "split", "sub", "gsub", "match", "sprintf", "sin", "cos", "atan2", "exp", "log",
        "sqrt", "int", "rand", "srand", "tolower", "toupper", "strftime", "systime", "mktime", "gensub",
    ];
    // Those that run something or lead elsewhere; and names that are known
    // to one version of awk only, as functions or as doors to its inside.
    const REFUSED: &[&str] = &[
        "system",
        "getline",
        "close",
        "fflush",
        "ENVIRON",
        "PROCINFO",
        "ARGV",
        "ARGC",
        "ARGIND",
        "SYMTAB",
        "FUNCTAB",
        "function",
        "func",
        "namespace",
        "include",
        "load",
        "BEGINFILE",
        "ENDFILE",
        "switch",
        "case",
        "default",
        "nextfile",
        "extension",
        "asort",
        "asorti",
        "isarray",
        "typeof",
        "patsplit",
    ];
    let s: Vec<char> = program.chars().collect();
    let (mut at, mut before, mut printing) = (0, Before::Other, false);
    // For each open parenthesis whether it belongs to an if, while or for.
    let mut open = Vec::new();
    let mut word = String::new();
    while let Some(c) = s.get(at).copied() {
        let previous = std::mem::take(&mut word);
        at += 1;
        match c {
            ' ' | '\t' => {
                word = previous; // "if (" is as "if("
                continue;
            }
            '\n' => before = Before::Other,
            '#' => {
                while s.get(at).is_some_and(|c| *c != '\n') {
                    at += 1;
                }
            }
            ';' | '}' => {
                printing = false;
                before = Before::Other;
            }
            '{' | ',' | '[' | '~' | '!' | '?' | ':' | '=' | '<' | '*' | '%' | '^' | '$' => before = Before::Other,
            '(' => {
                let known = previous.is_empty() || KEYWORDS.contains(&&*previous) || FUNCTIONS.contains(&&*previous);
                if !known {
                    return Err(format!("the function {previous} in its program is not known to be read-only"));
                }
                open.push(matches!(&*previous, "if" | "while" | "for"));
                before = Before::Other;
            }
            ')' => {
                let head = open.pop().ok_or("its program has a syntax error")?;
                before = if head { Before::Unclear } else { Before::Value };
            }
            ']' => before = Before::Value,
            '+' | '-' => {
                let twice = s.get(at) == Some(&c);
                at += usize::from(twice);
                before = if twice { Before::Unclear } else { Before::Other };
            }
            '&' | '|' => {
                if s.get(at) != Some(&c) {
                    return Err(format!("{c:?} in its program may run a command"));
                }
                at += 1;
                before = Before::Other;
            }
            '>' => {
                if printing {
                    return Err("\">\" after print in its program may write a file".into());
                }
                before = Before::Other;
            }
            '"' => {
                loop {
                    let c = *s.get(at).ok_or("a text in its program is not closed")?;
                    at += 1;
                    match c {
                        '"' => break,
                        '\n' => return Err("a text in its program is not closed".into()),
                        '\\' if s.get(at).is_some_and(|c| *c != '\n') => at += 1,
                        '\\' => return Err("a text over several lines is not understood".into()),
                        _ => {}
                    }
                }
                before = Before::Value;
            }
            '/' => match before {
                Before::Value => before = Before::Other,
                Before::Other => {
                    at = skip_regex(&s, at, '/')?;
                    before = Before::Value;
                }
                Before::Unclear => return Err("a \"/\" in its program is not understood".into()),
            },
            '0'..='9' | '.' => {
                at = after_number(&s, at - 1).ok_or("a number in its program is not understood")?;
                before = Before::Value;
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                word.push(c);
                while let Some(c) = s.get(at).filter(|c| c.is_ascii_alphanumeric() || **c == '_') {
                    word.push(*c);
                    at += 1;
                }
                if REFUSED.contains(&&*word) {
                    return Err(format!("{word} in its program is not known to be read-only"));
                }
                printing |= matches!(&*word, "print" | "printf");
                before = match &*word {
                    "length" | "getline" => Before::Unclear, // with or without ( )
                    w if KEYWORDS.contains(&w) => Before::Other,
                    _ => Before::Value,
                };
            }
            c => return Err(format!("{c:?} in its program is not understood")),
        }
    }
    Ok(())
}

/// Where the number that starts at `at` ends: `12`, `1.5`, `.5` or `1e-3`.
/// `None` if it is none or a letter follows, which may begin a word: in
/// `1system("x")` awk sees a 1 and a call.
fn after_number(s: &[char], mut at: usize) -> Option<usize> {
    let digits = |at: usize| s[at..].iter().take_while(|c| c.is_ascii_digit()).count();
    let whole = digits(at);
    at += whole;
    if s.get(at) == Some(&'.') {
        let part = digits(at + 1);
        if whole + part == 0 {
            return None;
        }
        at += 1 + part;
    }
    if matches!(s.get(at), Some('e' | 'E')) {
        at += 1 + usize::from(matches!(s.get(at + 1), Some('+' | '-')));
        let power = digits(at);
        if power == 0 {
            return None;
        }
        at += power;
    }
    let ends = s.get(at).is_none_or(|c| !(c.is_alphanumeric() || "_.".contains(*c)));
    ends.then_some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sed_scripts() {
        for ok in [
            "",
            "p",
            "1,10p",
            "$p",
            "$!d",
            "5q",
            "s/a/b/",
            "s/a/b/g;s/c/d/2p",
            "s|/usr/bin|x|",
            "s,a,\\,w x,",
            "/a/,/b/p",
            "/^#/d; /^$/d",
            "/a/I!{s/x/y/;p}",
            "s/[[:space:]]*$//",
            "s/[^]a]//",
            "/start/,+3p",
            "1~2d",
            "y/abc/xyz/",
            "N;P;D",
            "s/\\(a\\)/\\1/\ns/x/y/",
            "s/e/w/",
            "s/a\\/w/b/",
            "/x/{\np\n}",
        ] {
            assert_eq!(sed_only_edits(ok), Ok(()), "{ok}");
        }
        for bad in [
            "w /etc/passwd",
            "1w x",
            "$!w x",
            "s/a/b/w /etc/x",
            "s/a/b/gw x",
            "s/a/b/e",
            "s/a/b/ge",
            "s/a/reboot/ e",
            "e reboot",
            "1e",
            "/x/e",
            "1!e",
            "1,2e",
            "p;e reboot",
            "p\ne reboot",
            "{e\n}",
            "{p};e",
            "r /etc/shadow",
            "R x",
            "W x",
            "a\\\ntext",
            "i x",
            "c x",
            "b x",
            ":x",
            "t",
            "F",
            "v",
            "z",
            "#n\ne x",
            "\\,x,e",
            "\\ea",
            "s/a/b",
            "s/a",
            "s",
            "/a",
            "s/[/]/w x/",
            "s/[/]e/",
            "s/[\\/]/b/",
            "s/a/b\\\n/;e",
            "ssasbse",
            "s\na\nb\ne",
            "s a b e",
            "y/a/b/e",
            "pe",
            "p e",
            "5qe",
            "s/[[:x/]:]/b/",
            "s/a/b/M",
            "0~3e",
            "l 5",
            "1,/x/e",
        ] {
            assert!(sed_only_edits(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn awk_programs() {
        for ok in [
            "",
            "{print $1}",
            "{print}",
            "NR>1{print $1, $NF}",
            "$3 > 5 {print $1 \" \" $2}",
            "/foo/ {print}",
            "!/foo/",
            "$1 ~ /^a[0-9]+$/ && $2 != \"x\" {n++} END {print n}",
            "BEGIN {FS=\":\"} {printf \"%s\\n\", $1}",
            "{s+=$1} END {print s/1024/1024 \" MB\"}",
            "{print (s+1)/1024}",
            "{ if ($1 >= 3) print $2; else print \"no\" }",
            "{a[$1]++} END {for (k in a) print k, a[k]}",
            "{print length($0)}",
            "{gsub(/ +/, \" \"); print toupper($0)}",
            "/a/,/b/ # comment w > x\n{print}",
            "{print a?b:c}",
            "NR==1 || /x/",
            "{print \"a > b | c\"}",
            "$2/$3 > 4",
            "NR>1&&$1>1.5{print $1*1024, .5, 1., 1e3, 2.5E-3+1}",
            "{print $1/1024/2}",
        ] {
            assert_eq!(awk_only_computes(ok), Ok(()), "{ok}");
        }
        for bad in [
            "{system(\"reboot\")}",
            "BEGIN{system (\"reboot\")}",
            "{print > \"/etc/passwd\"}",
            "{print $1 >> \"x\"}",
            "{print $1>\"x\"}",
            "{print($1)>\"x\"}",
            "{printf \"%s\", $1 > $2}",
            "{print $1,\n$2 > \"x\"}",
            "{print | \"sh\"}",
            "{print |& \"sh\"}",
            "{\"reboot\" | getline}",
            "{getline < \"/etc/shadow\"}",
            "{while ((getline l < \"/etc/shadow\") > 0) print l}",
            "BEGIN{print ENVIRON[\"X\"]}",
            "BEGIN{ARGV[1]=\"/etc/shadow\"}",
            "BEGIN{ARGV [1]=\"/etc/shadow\"; ARGC=2}",
            "function f(x) {return x} {print f(1)}",
            "@include \"x\"",
            "@load \"x\"",
            "BEGIN{f=\"system\"; @f(\"reboot\")}",
            "BEGIN{close(\"x\")}",
            "{foo(1)}",
            // Words that follow a number at once.
            "BEGIN{x=1system(\"reboot\")}",
            "BEGIN{x=1.system(\"reboot\")}",
            "BEGIN{x=1.5system(\"reboot\")}",
            "BEGIN{x=.system(\"reboot\")}",
            "BEGIN{x=.5system(\"reboot\")}",
            "BEGIN{x=1e5system(\"reboot\")}",
            "BEGIN{x=1e+5system(\"reboot\")}",
            "BEGIN{x=1e+system(\"reboot\")}",
            "BEGIN{x=1esystem(\"reboot\")}",
            "BEGIN{x=0x1system(\"reboot\")}",
            "BEGIN{x=1_system(\"reboot\")}",
            "BEGIN{x=1.2.system(\"reboot\")}",
            "BEGIN{while(1getline)print}",
            "BEGIN{print 1ENVIRON[\"X\"]}",
            "BEGIN{1printf \"a\" > \"x\"}",
            "{print \"a\" \"b",
            "{print /a",
            // What looks like a regular expression or a text and is none.
            "{x=1 /2; print \"/ > \" >\"x\"}",
            "{print a++/b; system(\"x\")/1}",
            "{if (x) /\"/; print \"\\\"\" > \"x\"}",
            "{print length /2; print \"/\" > \"x\"}",
            "{print /[/]/; print \"/]/\" > \"x\"}",
            "{print a\\\n > \"x\"}",
            "{print `x`}",
            "{print 'x'}",
            "/a\\",
            ")",
        ] {
            assert!(awk_only_computes(bad).is_err(), "{bad}");
        }
    }
}
