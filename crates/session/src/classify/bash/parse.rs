//! A parser for a small part of bash's language, just as bash reads it.
//! Whatever is not known to be read here as bash reads it is an error, whose
//! text says what it is.

/// The longest script that is looked at.
const MAX_SCRIPT: usize = 64 << 10;
/// How deep commands may be nested.
const MAX_DEPTH: usize = 16;

const NO_ARITHMETIC: &str = "arithmetic with anything but whole numbers, + - * / % and ( ), or without a result, is not understood";

pub type Result<T> = std::result::Result<T, String>;

/// Commands one after the other, each with those joined to it by && and ||.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct List(pub Vec<Vec<Pipeline>>);

/// The commands of a pipeline.
pub type Pipeline = Vec<Command>;

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub body: Body,
    pub redirections: Vec<Redirection>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Simple {
        assignments: Vec<(String, Word)>,
        words: Vec<Word>,
    },
    /// `for name in words; do body; done`
    For {
        name: String,
        words: Vec<Word>,
        body: List,
    },
    /// While and until: the condition and the body.
    While(List, List),
    /// Each condition with its commands, and those of else.
    If(Vec<(List, List)>, Option<List>),
    /// `{ …; }`
    Group(List),
    /// `( … )`
    Subshell(List),
}

/// Only those that write nothing: to /dev/null, stdout or stderr.
#[derive(Clone, Debug, PartialEq)]
pub enum Redirection {
    Out,
    /// Stdin from a file.
    In(Word),
}

/// A word as written, before anything in it is replaced.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Word {
    pub parts: Vec<Part>,
    /// Some of it is quoted (or escaped), so it is no reserved word.
    pub quoted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    /// `*`, `?` or `[…]`: what names of files are put in for.
    Glob,
    /// `$name` or `${name}`; `changed` if only a part of the value is meant, as
    /// in `${name%.*}`.
    Var {
        name: String,
        quoted: bool,
        changed: bool,
    },
    /// `$(…)`
    Output {
        list: List,
        quoted: bool,
    },
    /// `$((…))` of numbers.
    Number,
    /// `~` or `~/` at the start.
    Home,
}

impl Word {
    /// The word if it is written out and nothing in it is quoted.
    fn bare(&self) -> Option<&str> {
        match &self.parts[..] {
            [Part::Text(t)] if !self.quoted => Some(t),
            _ => None,
        }
    }
}

/// Parses a whole script.
pub fn parse(script: &str) -> Result<List> {
    if script.len() > MAX_SCRIPT {
        return Err("the script is too long to be checked".into());
    }
    if let Some(c) = script.chars().find(|c| c.is_control() && !matches!(c, '\n' | '\t')) {
        return Err(format!("the script contains a control character ({})", c.escape_unicode()));
    }
    let mut p = Parser { text: script.chars().collect(), at: 0, depth: 0, outputs: 0 };
    let list = p.list(&[])?;
    match p.peek() {
        None => Ok(list),
        Some(c) => Err(format!("{c:?} in this place is not understood")),
    }
}

struct Parser {
    text: Vec<char>,
    at: usize,
    depth: usize,
    /// How many `$(` are open.
    outputs: usize,
}

/// The characters that end a word when they are not quoted.
fn ends_word(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '|' | '&' | ';' | '(' | ')' | '<' | '>')
}

/// Whether `s` is the name of a variable.
pub fn is_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.text.get(self.at).copied()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.text.get(self.at + n).copied()
    }

    /// Goes past `s` if it comes next.
    fn eat(&mut self, s: &str) -> bool {
        let n = s.chars().count();
        let found = self.text.get(self.at..self.at + n).is_some_and(|t| t.iter().copied().eq(s.chars()));
        if found {
            self.at += n;
        }
        found
    }

    /// Goes past blanks, joined lines (after a blank only: elsewhere what they
    /// join can be one word or operator, or `$x` and more of the name) and a
    /// comment. (Not one in `$(…)`, where
    /// old versions of bash look for the end in comments too.)
    fn blanks(&mut self) {
        loop {
            match self.peek() {
                Some(' ' | '\t') => self.at += 1,
                Some('\\') if self.peek_at(1) == Some('\n') && self.after_blank() => self.at += 2,
                Some('#') if self.outputs == 0 => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                _ => return,
            }
        }
    }

    fn after_blank(&self) -> bool {
        self.at.checked_sub(1).is_none_or(|i| matches!(self.text[i], ' ' | '\t' | '\n'))
    }

    /// [`Parser::blanks`], also over ends of lines.
    fn lines(&mut self) {
        self.blanks();
        while self.eat("\n") {
            self.blanks();
        }
    }

    /// The reserved word that comes next, if one does.
    fn reserved(&self) -> Option<&'static str> {
        let word: String = self.text[self.at..].iter().take(12).take_while(|c| !ends_word(**c)).collect();
        ["if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "{", "}", "!"]
            .into_iter()
            .find(|w| *w == word)
    }

    /// Goes past the reserved word `word`, which must come next.
    fn expect(&mut self, word: &str) -> Result<()> {
        self.lines();
        if self.reserved() != Some(word) {
            return Err(format!("the script has a syntax error: {word:?} is missing"));
        }
        self.at += word.len();
        Ok(())
    }

    fn deeper<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_DEPTH {
            return Err("the script is nested too deep to be checked".into());
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }

    /// Commands up to one of the reserved words `ends`, a `)` or the end.
    fn list(&mut self, ends: &[&str]) -> Result<List> {
        self.deeper(|p| {
            let mut list = Vec::new();
            loop {
                p.lines();
                match p.peek() {
                    None | Some(')') => break,
                    _ if p.reserved().is_some_and(|w| ends.contains(&w)) => break,
                    _ => {}
                }
                let mut joined = vec![p.pipeline()?];
                loop {
                    p.blanks();
                    if !(p.eat("&&") || p.eat("||")) {
                        break;
                    }
                    p.lines();
                    joined.push(p.pipeline()?);
                }
                list.push(joined);
                match p.peek() {
                    Some('\n') => {}
                    Some(';') if p.peek_at(1) != Some(';') => p.at += 1,
                    Some('&') => return Err("running a command in the background (&) is not read-only".into()),
                    None | Some(')') => break,
                    Some(c) => return Err(format!("{c:?} in this place is not understood")),
                }
            }
            Ok(List(list))
        })
    }

    /// [`Parser::list`] of at least one command.
    fn commands(&mut self, ends: &[&str]) -> Result<List> {
        let list = self.list(ends)?;
        if list.0.is_empty() {
            return Err("the script has a syntax error: a command is missing".into());
        }
        Ok(list)
    }

    fn pipeline(&mut self) -> Result<Pipeline> {
        self.blanks();
        if self.reserved() == Some("!") {
            self.at += 1;
            self.blanks();
        }
        let mut commands = vec![self.command()?];
        loop {
            self.blanks();
            if self.peek() != Some('|') || self.peek_at(1) == Some('|') {
                return Ok(commands);
            }
            self.at += 1;
            if self.peek() == Some('&') {
                return Err("\"|&\" is not understood; write 2>&1 |".into());
            }
            self.lines();
            commands.push(self.command()?);
        }
    }

    fn command(&mut self) -> Result<Command> {
        if self.eat("(") {
            if self.peek() == Some('(') {
                return Err("arithmetic commands are not understood".into());
            }
            let list = self.commands(&[])?;
            if !self.eat(")") {
                return Err("the script has a syntax error: \")\" is missing".into());
            }
            return self.compound(Body::Subshell(list));
        }
        let Some(word) = self.reserved() else { return self.simple() };
        self.at += word.len();
        let body = match word {
            "{" => {
                let list = self.commands(&["}"])?;
                self.expect("}")?;
                Body::Group(list)
            }
            "while" | "until" => {
                let condition = self.commands(&["do"])?;
                Body::While(condition, self.do_done()?)
            }
            "for" => self.for_loop()?,
            "if" => {
                let mut branches = Vec::new();
                loop {
                    let condition = self.commands(&["then"])?;
                    self.expect("then")?;
                    branches.push((condition, self.commands(&["elif", "else", "fi"])?));
                    self.lines();
                    match self.reserved() {
                        Some("elif") => self.at += 4,
                        Some("else") => {
                            self.at += 4;
                            let other = self.commands(&["fi"])?;
                            self.expect("fi")?;
                            break Body::If(branches, Some(other));
                        }
                        _ => {
                            self.expect("fi")?;
                            break Body::If(branches, None);
                        }
                    }
                }
            }
            _ => return Err(format!("the script has a syntax error at {word:?}")),
        };
        self.compound(body)
    }

    /// The redirections after a compound command.
    fn compound(&mut self, body: Body) -> Result<Command> {
        let mut redirections = Vec::new();
        loop {
            self.blanks();
            match self.redirection()? {
                Some(r) => redirections.push(r),
                None => break,
            }
        }
        match self.peek() {
            None | Some('\n' | ';' | '|' | '&' | ')') => Ok(Command { body, redirections }),
            Some(c) => Err(format!("{c:?} in this place is not understood")),
        }
    }

    fn do_done(&mut self) -> Result<List> {
        self.expect("do")?;
        let body = self.commands(&["done"])?;
        self.expect("done")?;
        Ok(body)
    }

    fn for_loop(&mut self) -> Result<Body> {
        self.blanks();
        let name = self.word()?;
        let name = match name.bare() {
            Some(n) if is_name(n) => n.to_string(),
            _ => return Err("this kind of for loop is not understood".into()),
        };
        self.lines();
        if !(self.eat("in") && self.peek().is_some_and(|c| matches!(c, ' ' | '\t'))) {
            return Err("only for loops with \"in\" are understood".into());
        }
        let mut words = Vec::new();
        loop {
            self.blanks();
            match self.peek() {
                Some(';' | '\n') => break,
                Some(c) if !ends_word(c) => words.push(self.word()?),
                _ => return Err("the script has a syntax error in a for loop".into()),
            }
        }
        self.eat(";");
        Ok(Body::For { name, words, body: self.do_done()? })
    }

    fn simple(&mut self) -> Result<Command> {
        let (mut assignments, mut words, mut redirections) = (Vec::new(), Vec::new(), Vec::new());
        loop {
            self.blanks();
            if let Some(r) = self.redirection()? {
                redirections.push(r);
                continue;
            }
            match self.peek() {
                Some('(') => return Err("functions and arrays are not understood".into()),
                Some(c) if !ends_word(c) => {}
                _ => break,
            }
            if words.is_empty() {
                if let Some(name) = self.assignment() {
                    let value = match self.peek() {
                        Some('(') => return Err("arrays are not understood".into()),
                        Some(c) if !ends_word(c) => self.word()?,
                        _ => Word::default(),
                    };
                    assignments.push((name, value));
                    continue;
                }
            }
            let word = self.word()?;
            if words.is_empty() && assignments.is_empty() && redirections.is_empty() && word.bare() == Some("[[") {
                return self.test(word);
            }
            words.push(word);
        }
        if assignments.is_empty() && words.is_empty() && redirections.is_empty() {
            return Err("the script has a syntax error: a command is missing".into());
        }
        Ok(Command { body: Body::Simple { assignments, words }, redirections })
    }

    /// The rest of a `[[ … ]]`, whose `[[` is `start`. `[[ a && b ]]` is read as
    /// `[[ a ]] && [[ b ]]`: which of them count is another matter, but not
    /// what they do.
    fn test(&mut self, start: Word) -> Result<Command> {
        let not_understood = || Err("this test with [[ is not understood".into());
        let mut end = Word::default();
        end.text("]]".into());
        let (mut joined, mut words) = (Vec::new(), vec![start.clone()]);
        loop {
            self.blanks();
            let more = self.eat("&&") || self.eat("||");
            if !more {
                match self.peek() {
                    Some(c) if !ends_word(c) => words.push(self.word()?),
                    _ => return not_understood(),
                }
                if words.last().and_then(Word::bare) != Some("]]") {
                    continue;
                }
                words.pop();
            }
            if words.len() == 1 {
                return not_understood();
            }
            words.push(end.clone());
            let words = std::mem::replace(&mut words, vec![start.clone()]);
            let body = Body::Simple { assignments: Vec::new(), words };
            joined.push(vec![Command { body, redirections: Vec::new() }]);
            if !more {
                return self.compound(Body::Group(List(vec![joined])));
            }
        }
    }

    /// Goes past `name=`, if that comes next.
    fn assignment(&mut self) -> Option<String> {
        let name: String =
            self.text[self.at..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == '_').collect();
        if !is_name(&name) || self.peek_at(name.len()) != Some('=') {
            return None;
        }
        self.at += name.len() + 1;
        Some(name)
    }

    /// A redirection, if one comes next.
    fn redirection(&mut self) -> Result<Option<Redirection>> {
        // A number that touches it is a file descriptor.
        let digits = self.text[self.at..].iter().take_while(|c| c.is_ascii_digit()).count();
        if !matches!(self.peek_at(digits), Some('<' | '>'))
            && !(self.peek() == Some('&') && self.peek_at(1) == Some('>'))
        {
            return Ok(None);
        }
        let refused = |what: &str| Err(format!("redirecting output to {what} is not read-only"));
        let number: String = self.text[self.at..self.at + digits].iter().collect();
        self.at += digits;
        if self.eat("<") {
            if !number.is_empty() && number != "0" || matches!(self.peek(), Some('<' | '>' | '&' | '(')) {
                return Err("this kind of redirection (<) is not understood".into());
            }
            self.blanks();
            return match self.peek() {
                Some(c) if !ends_word(c) => Ok(Some(Redirection::In(self.word()?))),
                _ => Err("the script has a syntax error at \"<\"".into()),
            };
        }
        if !matches!(&*number, "" | "1" | "2") {
            return refused(&format!("file descriptor {number}"));
        }
        let both = self.eat("&");
        self.at += 1; // the ">"
        self.eat(">");
        if !both && self.eat("&") {
            let to = self.peek();
            if matches!(to, Some('1' | '2')) && self.peek_at(1).is_none_or(ends_word) {
                self.at += 1;
                return Ok(Some(Redirection::Out));
            }
            return refused("another file descriptor");
        }
        self.blanks();
        if !self.peek().is_some_and(|c| !ends_word(c)) {
            return Err("this kind of redirection (>) is not understood".into());
        }
        let to = self.word()?;
        match to.bare() {
            Some("/dev/null" | "/dev/stdout" | "/dev/stderr") => Ok(Some(Redirection::Out)),
            Some(file) => refused(&format!("a file ({file})")),
            None => refused("a file"),
        }
    }

    fn word(&mut self) -> Result<Word> {
        let mut w = Word::default();
        let start = self.at;
        // `[` alone is a command.
        if self.eat("[[") || self.eat("[") {
            if self.peek().is_none_or(ends_word) {
                let text = self.text[start..self.at].iter().collect();
                return Ok(Word { parts: vec![Part::Text(text)], quoted: false });
            }
            self.at = start;
        }
        while let Some(c) = self.peek().filter(|c| !ends_word(*c)) {
            self.at += 1;
            match c {
                '#' if self.at == start + 1 => return Err("comments in $(…) are not understood".into()),
                '\'' => {
                    w.quoted = true;
                    let len = self.text[self.at..].iter().position(|c| *c == '\'').ok_or("a quote is not closed")?;
                    w.text(self.text[self.at..self.at + len].iter().collect());
                    self.at += len + 1;
                }
                '"' => {
                    w.quoted = true;
                    self.double_quoted(&mut w)?;
                }
                '\\' => match self.peek() {
                    Some('\n') => return Err("a line may only be continued after a blank".into()),
                    Some(c) => {
                        w.quoted = true;
                        w.text(c.into());
                        self.at += 1;
                    }
                    None => return Err("the script has a syntax error at its end".into()),
                },
                '$' => self.dollar(&mut w, false)?,
                '`' => return Err("backquotes are not understood; write $(…)".into()),
                '*' | '?' => w.parts.push(Part::Glob),
                '[' => self.bracket(&mut w)?,
                '~' if self.at == start + 1 && self.peek().is_none_or(|c| c == '/' || ends_word(c)) => {
                    w.parts.push(Part::Home)
                }
                '{' if self.eat("}") => w.text("{}".into()),
                '{' | '}' | '~' => {
                    return Err(format!("{c:?} in {:?} is not understood; put it in quotes", self.around(start)))
                }
                c if c.is_alphanumeric() || "!#%+,-./:=@]^_".contains(c) => w.text(c.into()),
                c => return Err(format!("{c:?} in {:?} is not understood; put it in quotes", self.around(start))),
            }
        }
        Ok(w)
    }

    /// The text from `start`, for an error.
    fn around(&self, start: usize) -> String {
        self.text[start..].iter().take(30).take_while(|c| **c != '\n').collect()
    }

    /// A `[…]` pattern, after its `[`.
    fn bracket(&mut self, w: &mut Word) -> Result<()> {
        let mut first = true;
        loop {
            match self.peek() {
                Some(']') if !first => break,
                Some(c) if c.is_alphanumeric() || "!^-_.,:=@+%".contains(c) => {}
                _ => return Err("this pattern with [ is not understood; put it in quotes".into()),
            }
            first = false;
            self.at += 1;
        }
        self.at += 1;
        w.parts.push(Part::Glob);
        Ok(())
    }

    fn double_quoted(&mut self, w: &mut Word) -> Result<()> {
        w.text(String::new()); // also for ""
        loop {
            let c = self.peek().ok_or("a quote is not closed")?;
            self.at += 1;
            match c {
                '"' => return Ok(()),
                '\\' => match self.peek() {
                    Some('\n') => return Err("a line may only be continued after a blank".into()),
                    Some(c @ ('$' | '`' | '"' | '\\')) => {
                        w.text(c.into());
                        self.at += 1;
                    }
                    _ => w.text('\\'.into()),
                },
                '$' => self.dollar(w, true)?,
                '`' => return Err("backquotes are not understood; write $(…)".into()),
                c => w.text(c.into()),
            }
        }
    }

    /// What follows a `$`.
    fn dollar(&mut self, w: &mut Word, quoted: bool) -> Result<()> {
        if self.eat("((") {
            return self.arithmetic(w);
        }
        if self.eat("(") {
            self.outputs += 1;
            let list = self.commands(&[])?;
            self.outputs -= 1;
            if !self.eat(")") {
                return Err("the script has a syntax error: \")\" is missing".into());
            }
            w.parts.push(Part::Output { list, quoted });
            return Ok(());
        }
        let braces = self.eat("{");
        let name = match self.peek() {
            // One of these has one character: $10 is $1 and a 0.
            Some(c @ ('?' | '$' | '#')) => c.to_string(),
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                self.text[self.at..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == '_').collect()
            }
            // Before anything else it is only a dollar sign.
            Some(' ' | '\t' | '\n' | '/' | '.' | ',' | ':' | ')' | '|' | ']') | None if !braces => {
                w.text('$'.into());
                return Ok(());
            }
            Some('"') if quoted => {
                w.text('$'.into());
                return Ok(());
            }
            _ => return Err("this use of $ is not understood".into()),
        };
        self.at += name.chars().count();
        let mut changed = false;
        if braces {
            // Not of $# and the like: ${#…} is a length.
            changed = is_name(&name) && ["##", "#", "%%", "%", ":-"].iter().any(|op| self.eat(op));
            if changed {
                while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || "*?./_-:, @=+".contains(c)) {
                    self.at += 1;
                }
            }
            if !self.eat("}") {
                return Err("this use of ${…} is not understood".into());
            }
        }
        w.parts.push(Part::Var { name, quoted, changed });
        Ok(())
    }

    /// The rest of a `$((…))`: only numbers, as a variable's value would be
    /// evaluated too. It is worked out here: at an error (a division by zero,
    /// say) bash drops the rest of the line, but goes on with the next.
    fn arithmetic(&mut self, w: &mut Word) -> Result<()> {
        self.sum()?;
        if !self.eat("))") {
            return Err(NO_ARITHMETIC.into());
        }
        w.parts.push(Part::Number);
        Ok(())
    }

    fn sum(&mut self) -> Result<i64> {
        let mut value = self.product()?;
        loop {
            value = match self.operator("+-") {
                Some('+') => value.checked_add(self.product()?),
                Some(_) => value.checked_sub(self.product()?),
                None => return Ok(value),
            }
            .ok_or(NO_ARITHMETIC)?;
        }
    }

    fn product(&mut self) -> Result<i64> {
        let mut value = self.number()?;
        loop {
            value = match self.operator("*/%") {
                Some('*') => value.checked_mul(self.number()?),
                Some('/') => value.checked_div(self.number()?),
                Some(_) => value.checked_rem(self.number()?),
                None => return Ok(value),
            }
            .ok_or(NO_ARITHMETIC)?;
        }
    }

    /// The one of `operators` that comes next, if one does, after blanks.
    fn operator(&mut self, operators: &str) -> Option<char> {
        while self.peek() == Some(' ') {
            self.at += 1;
        }
        let c = self.peek().filter(|c| operators.contains(*c))?;
        self.at += 1;
        Some(c)
    }

    /// A number without a sign, or something in parentheses.
    fn number(&mut self) -> Result<i64> {
        if self.operator("(").is_some() {
            let value = self.deeper(Self::sum)?;
            return self.operator(")").map(|_| value).ok_or(NO_ARITHMETIC.into());
        }
        let digits: String = self.text[self.at..].iter().take_while(|c| c.is_ascii_digit()).collect();
        self.at += digits.len();
        // 010 is octal.
        match digits.starts_with('0') && digits != "0" {
            true => Err(NO_ARITHMETIC.into()),
            false => digits.parse().map_err(|_| NO_ARITHMETIC.into()),
        }
    }
}

impl Word {
    fn text(&mut self, s: String) {
        match self.parts.last_mut() {
            Some(Part::Text(t)) => t.push_str(&s),
            _ => self.parts.push(Part::Text(s)),
        }
    }
}
