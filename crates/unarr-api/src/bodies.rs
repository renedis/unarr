//! A request body read as the originals' model binding reads it: into the
//! class of the action, a member at a time, whatever the resource.
//!
//! What a class has is in `bodies/<app>.txt`, which `scripts/body-types.py`
//! writes from the original's sources. A value of another type than its
//! member's ends the reading, and so does what is not JSON, with the message
//! and the place System.Text.Json gives. Names are read in any case, a number may be a text, an enum's name
//! in any case or its number, and a comma may stand after the last member. A
//! member that is left out has the default of its type. What comes out has
//! the names and the values as the original writes them, so the actions need
//! to know nothing of this. A member the class does not have is kept as it
//! is: no original reads it.

use std::sync::LazyLock;

use serde_json::{json, Map, Number, Value};
use unarr_core::Personality;

use crate::routes::importlist_writes::lower_first;

/// How deep a body may go: `JsonOptions.MaxDepth` of MVC.
const DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq)]
enum Type {
    Bool,
    Int,
    Long,
    Uint,
    /// `double`, `float` and `decimal`, by their .NET name.
    Real(&'static str),
    Text,
    Date,
    Span,
    /// `KeyValuePair<string, string>`: a header of a webhook.
    Pair,
    /// `object`: whatever it is.
    Any,
    List(Box<Type>),
    Array(Box<Type>),
    Set(Box<Type>),
    Map(Box<Type>),
    /// A class or an enum, by its place in the table.
    Named(usize),
    Nullable(Box<Type>),
}

struct Member {
    name: &'static str,
    kind: Type,
    /// The value when it is left out: null where nothing is said of it.
    left_out: Option<Value>,
}

enum Item {
    Class {
        full: &'static str,
        members: Vec<Member>,
        /// Its constructor takes the members: a value one cannot be made of
        /// is told of the class.
        built: bool,
    },
    Enum {
        full: &'static str,
        members: Vec<(&'static str, i64)>,
    },
}

struct Action {
    method: &'static str,
    path: &'static str,
    kind: Type,
    /// A refusal is `application/json` (`[Produces]`), as every answer.
    plain: bool,
}

/// What one original reads, of every action that has a body.
pub(crate) struct Bodies {
    items: Vec<Item>,
    actions: Vec<Action>,
    /// The fields of every kind of provider settings, and of condition.
    settings: Vec<(&'static str, Vec<Member>)>,
    /// The class of every command, by the name that picks it.
    commands: Vec<(&'static str, Type)>,
    /// Prowlarr's `BooleanConverter` reads 1 and 0.
    numbers_are_bools: bool,
    /// .NET 10, of Radarr and Prowlarr, reads a whole object or list before
    /// it finds that the member holds none.
    reads_ahead: bool,
}

static SONARR: LazyLock<Bodies> =
    LazyLock::new(|| Bodies::new(include_str!("bodies/sonarr.txt"), false, false));
static RADARR: LazyLock<Bodies> =
    LazyLock::new(|| Bodies::new(include_str!("bodies/radarr.txt"), false, true));
static LIDARR: LazyLock<Bodies> =
    LazyLock::new(|| Bodies::new(include_str!("bodies/lidarr.txt"), false, false));
static PROWLARR: LazyLock<Bodies> =
    LazyLock::new(|| Bodies::new(include_str!("bodies/prowlarr.txt"), true, true));

pub(crate) fn of(personality: Personality) -> &'static Bodies {
    match personality {
        Personality::Sonarr => &SONARR,
        Personality::Radarr => &RADARR,
        Personality::Lidarr => &LIDARR,
        Personality::Prowlarr => &PROWLARR,
    }
}

/// Why a body is not read, `errors` of the problem details: the member and
/// what is wrong.
#[derive(Debug, PartialEq)]
pub(crate) struct Refusal(pub(crate) String, pub(crate) String);

impl Refusal {
    /// A text that is not what its member's own converter reads.
    fn unreadable() -> Self {
        Refusal(String::new(), "The supplied value is invalid.".into())
    }

    /// No body, or `null`.
    pub(crate) fn empty() -> Self {
        Refusal(String::new(), "A non-empty request body is required.".into())
    }
}

impl Bodies {
    fn new(table: &'static str, numbers_are_bools: bool, reads_ahead: bool) -> Self {
        let names: Vec<&str> = table
            .lines()
            .filter(|line| line.starts_with("type ") || line.starts_with("enum "))
            .filter_map(|line| line.split(' ').nth(1))
            .collect();
        let kind_of = |text: &'static str| Type::new(text, &names);
        let mut items: Vec<Item> = Vec::with_capacity(names.len());
        let mut actions = Vec::new();
        let mut settings = Vec::new();
        let mut commands = Vec::new();
        for line in table.lines() {
            let mut words = line.split(' ');
            let (what, name) = (words.next(), words.next().unwrap_or_default());
            let full = match what {
                Some("fields") => "",
                _ => words.next().unwrap_or_default(),
            };
            match what {
                Some("body") => actions.push(Action {
                    method: name,
                    path: full,
                    kind: kind_of(words.next().unwrap_or("o")),
                    plain: words.next().is_some(),
                }),
                Some("command") => commands.push((name, kind_of(full))),
                Some("enum") => {
                    let mut next = 0;
                    let members = words
                        .map(|word| {
                            let (name, number) = word.split_once('=').unwrap_or((word, ""));
                            let number = number.parse().unwrap_or(next);
                            next = number + 1;
                            (name, number)
                        })
                        .collect();
                    items.push(Item::Enum { full, members });
                }
                _ => {
                    let members = words
                        .filter_map(|word| {
                            let (name, kind) = word.split_once(':')?;
                            let (kind, value) =
                                kind.split_once('=').map_or((kind, None), |(k, v)| (k, Some(v)));
                            Some(Member {
                                name,
                                kind: kind_of(kind),
                                left_out: value.map(|v| match v {
                                    "~" => Value::Null,
                                    v => serde_json::from_str(v).unwrap_or_else(|_| v.into()),
                                }),
                            })
                        })
                        .collect();
                    if what == Some("fields") {
                        settings.push((name, members));
                    } else {
                        let (full, built) =
                            full.strip_suffix("()").map_or((full, false), |full| (full, true));
                        items.push(Item::Class { full, members, built });
                    }
                }
            }
        }
        let mut bodies = Bodies {
            items,
            actions,
            settings,
            commands,
            numbers_are_bools,
            reads_ahead,
        };
        for at in 0..bodies.items.len() {
            let Item::Class { members, .. } = &bodies.items[at] else {
                continue;
            };
            let zeros: Vec<Option<Value>> = members.iter().map(|m| bodies.zero(&m.kind)).collect();
            let Item::Class { members, .. } = &mut bodies.items[at] else {
                continue;
            };
            for (member, zero) in members.iter_mut().zip(zeros) {
                member.left_out = member.left_out.take().or(zero);
            }
        }
        bodies
    }

    /// `default(T)` of what cannot be null. Of a date it is nothing: no
    /// action reads the first day of the calendar.
    fn zero(&self, kind: &Type) -> Option<Value> {
        match kind {
            Type::Bool => Some(false.into()),
            Type::Int | Type::Long | Type::Uint | Type::Real(_) => Some(0.into()),
            Type::Named(at) => match &self.items[*at] {
                Item::Enum { members, .. } => Some(value_of_enum(members, 0)),
                Item::Class { .. } => None,
            },
            _ => None,
        }
    }

    /// What the action reads: of `path`, without the prefix of the API.
    fn action(&self, method: &str, path: &str) -> Option<&Action> {
        let matches = |template: &str| {
            let (mut wanted, mut given) = (template.split('/'), path.split('/'));
            loop {
                match (wanted.next(), given.next()) {
                    (None, None) => return true,
                    // `RestPutById`: `{id:int?}`.
                    (Some("{id}"), None) => return method == "PUT",
                    (Some(w), Some(g)) if w.eq_ignore_ascii_case(g) => {}
                    (Some("{id}"), Some(g)) if g.parse::<i64>().is_ok() => {}
                    (Some(w), Some(_)) if w.starts_with('{') && w != "{id}" => {}
                    _ => return false,
                }
            }
        };
        self.actions
            .iter()
            .find(|action| action.method == method && matches(action.path))
    }

    /// Whether the action's refusals are plain JSON.
    pub(crate) fn plain(&self, method: &str, path: &str) -> bool {
        self.action(method, path).is_some_and(|action| action.plain)
    }

    /// The body as the action has it, or why it has none. `None`: the action
    /// is not in the table.
    pub(crate) fn read(&self, method: &str, path: &str, text: &[u8]) -> Option<Result<Value, Refusal>> {
        let kind = &self.action(method, path)?.kind;
        let read = Reader::new(self, text).whole(kind);
        if path != "/command" {
            return Some(read);
        }
        // `CommandController`: the body names a command, and is read again as
        // that command's own class. A name no command has is the action's to
        // refuse.
        Some(read.and_then(|resource| {
            let name = resource["name"].as_str().unwrap_or_default().trim();
            match self.commands.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                Some((_, kind)) => Reader::new(self, text).whole(kind),
                None => Ok(resource),
            }
        }))
    }

    /// A body whose class is not known.
    pub(crate) fn anything(&self, text: &[u8]) -> Result<Value, Refusal> {
        Reader::new(self, text).whole(&Type::Any)
    }

    /// `SchemaBuilder.GetValueConverter`: what a field of a provider's
    /// settings, or of a condition, holds once `value` is sent for it. A
    /// number is read from the text of whatever is sent, and is 0 when that
    /// is none; the rest is of its type or refused, with the reason.
    pub(crate) fn field(&self, settings: &str, name: &str, value: Value) -> Result<Value, String> {
        let members = self.settings.iter().find(|(s, _)| *s == settings);
        let Some(member) = members.and_then(|(_, m)| m.iter().find(|m| m.name == name)) else {
            return Ok(value);
        };
        let kind = &member.kind;
        let refused = || {
            let kind = self.name(kind).replace(".List`1", ".IEnumerable`1");
            format!("The JSON value could not be converted to {kind}.")
        };
        let strict = |of: &Type, value: &Value| {
            let text = value.to_string();
            Reader::new(self, text.as_bytes())
                .whole(of)
                .map_err(|_| refused())
        };
        match (kind, value) {
            (Type::Int | Type::Real(_), value) => Ok(number_of(kind, &value).unwrap_or(0.into())),
            (Type::Nullable(of), value) => Ok(number_of(of, &value).unwrap_or(Value::Null)),
            (Type::List(_) | Type::Array(_), Value::Null) => Ok(Value::Array(Vec::new())),
            (Type::List(of) | Type::Array(of), Value::Array(items)) => items
                .iter()
                // `GetInt32` reads no text.
                .map(|item| match (&**of, item) {
                    (Type::Int, Value::String(_)) => Err(refused()),
                    _ => strict(of, item),
                })
                .collect(),
            (Type::List(of) | Type::Array(of), value) if **of != Type::Pair => text_of(&value)
                .split(',')
                .filter(|part| !part.is_empty())
                .map(|part| strict(of, &part.trim().into()))
                .collect(),
            (Type::Bool, Value::Null) => Ok(false.into()),
            (_, Value::Null) => Ok(Value::Null),
            (_, value) => strict(kind, &value),
        }
    }

    /// Whether it is made of one text, number or word.
    fn is_scalar(&self, kind: &Type) -> bool {
        match kind {
            Type::List(_) | Type::Array(_) | Type::Set(_) | Type::Map(_) | Type::Pair | Type::Any => false,
            Type::Named(at) => matches!(self.items[*at], Item::Enum { .. }),
            _ => true,
        }
    }

    /// The type as .NET writes it in a message.
    fn name(&self, kind: &Type) -> String {
        match kind {
            Type::Bool => "System.Boolean".into(),
            Type::Int => "System.Int32".into(),
            Type::Long => "System.Int64".into(),
            Type::Uint => "System.UInt32".into(),
            Type::Real(name) => (*name).into(),
            Type::Text => "System.String".into(),
            Type::Date => "System.DateTime".into(),
            Type::Span => "System.TimeSpan".into(),
            Type::Pair => "System.Collections.Generic.KeyValuePair`2[System.String,System.String]".into(),
            Type::Any => "System.Object".into(),
            Type::List(of) => format!("System.Collections.Generic.List`1[{}]", self.name(of)),
            Type::Array(of) => format!("{}[]", self.name(of)),
            Type::Set(of) => format!("System.Collections.Generic.HashSet`1[{}]", self.name(of)),
            Type::Map(of) if **of == Type::Any => "System.Dynamic.ExpandoObject".into(),
            Type::Map(of) => format!(
                "System.Collections.Generic.Dictionary`2[System.String,{}]",
                self.name(of)
            ),
            Type::Named(at) => match &self.items[*at] {
                Item::Class { full, .. } | Item::Enum { full, .. } => (*full).into(),
            },
            Type::Nullable(of) => format!("System.Nullable`1[{}]", self.name(of)),
        }
    }
}

impl Type {
    fn new(text: &'static str, names: &[&str]) -> Self {
        if let Some(of) = text.strip_suffix('?') {
            return Type::Nullable(Box::new(Type::new(of, names)));
        }
        if let Some((open, of)) = text.split_at_checked(1).filter(|(open, _)| "[(<{".contains(open)) {
            let of = Box::new(Type::new(&of[..of.len() - 1], names));
            return match open {
                "[" => Type::List(of),
                "(" => Type::Array(of),
                "<" => Type::Set(of),
                _ => Type::Map(of),
            };
        }
        match text {
            "b" => Type::Bool,
            "i" => Type::Int,
            "l" => Type::Long,
            "u" => Type::Uint,
            "d" => Type::Real("System.Double"),
            "f" => Type::Real("System.Single"),
            "m" => Type::Real("System.Decimal"),
            "s" => Type::Text,
            "t" => Type::Date,
            "p" => Type::Span,
            "k" => Type::Pair,
            "o" => Type::Any,
            name => names
                .iter()
                .position(|n| *n == name)
                .map_or(Type::Any, Type::Named),
        }
    }
}

/// An enum's value as the originals write it: its name, or the number when
/// no member has it.
fn value_of_enum(members: &[(&str, i64)], number: i64) -> Value {
    match members.iter().find(|(_, n)| *n == number) {
        Some((name, _)) => (*name).into(),
        None => number.into(),
    }
}

/// `ContainsSpecialCharacters`: a name with one stands in brackets in a path.
fn special(c: char) -> bool {
    ". '/\"[]()\t\n\r\u{c}\u{8}\\\u{85}\u{2028}\u{2029}".contains(c)
}

struct Reader<'a> {
    bodies: &'a Bodies,
    text: &'a [u8],
    at: usize,
    path: String,
    depth: usize,
    /// Within an `object`: the path ends at it.
    any: bool,
    /// The class whose constructor takes the value that comes next.
    built: Option<&'static str>,
}

type Read = Result<Value, Refusal>;

/// `Utf8JsonReader`'s messages, where more than one place gives them.
const AFTER_A_VALUE: &str = "is invalid after a value. Expected either ',', '}', or ']'.";
const AFTER_A_SIGN: &str =
    "is invalid within a number, immediately after a sign character ('+' or '-'). Expected a digit ('0'-'9').";
const NO_DELIMITER: &str = "is an invalid end of a number. Expected a delimiter.";
const NO_END_OF_STRING: &str = "Expected end of string, but instead reached end of data.";

impl<'a> Reader<'a> {
    fn new(bodies: &'a Bodies, text: &'a [u8]) -> Self {
        Reader {
            bodies,
            text,
            at: 0,
            path: "$".into(),
            depth: 0,
            any: false,
            built: None,
        }
    }

    fn whole(&mut self, kind: &Type) -> Read {
        let value = self.value(kind)?;
        self.space();
        if self.at < self.text.len() {
            return Err(self.wrong("is invalid after a single JSON value. Expected end of data."));
        }
        Ok(value)
    }

    fn space(&mut self) {
        while self
            .peek()
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    /// The reading ends here, for this reason.
    fn stop(&self, what: &str) -> Refusal {
        let before = &self.text[..self.at];
        let line = before.iter().filter(|b| **b == b'\n').count();
        let byte = before.iter().rev().take_while(|b| **b != b'\n').count();
        let path = &self.path;
        let message = format!("{what} Path: {path} | LineNumber: {line} | BytePositionInLine: {byte}.");
        Refusal(path.clone(), message)
    }

    /// A byte as a message shows it.
    fn shown(byte: u8) -> String {
        match byte {
            b' '..=b'~' => char::from(byte).into(),
            _ => format!("0x{byte:02X}"),
        }
    }

    /// The byte here is not one that may come.
    fn wrong(&self, why: &str) -> Refusal {
        self.stop(&format!("'{}' {why}", Self::shown(self.text[self.at])))
    }

    /// The value here is not a `kind`. The place is after it, or after the
    /// bracket that opens it.
    fn refuse(&self, kind: &Type, built: Option<&str>) -> Refusal {
        let name = built.map_or_else(|| self.bodies.name(kind), str::to_owned);
        self.stop(&format!("The JSON value could not be converted to {name}."))
    }

    /// The first byte of the name, the value or the end that comes next. A
    /// comment is taken for one that follows a value, but after a comma.
    fn next(&mut self) -> Result<u8, Refusal> {
        self.space();
        let before = self.text[..self.at].trim_ascii_end().last();
        match self.peek() {
            Some(b'/') if matches!(before, Some(b'{' | b'[' | b':')) => Err(self.wrong(AFTER_A_VALUE)),
            Some(byte) => Ok(byte),
            None if self.depth == 0 => Err(self.stop(
                "The input does not contain any JSON tokens. Expected the input to start with a valid JSON token, when isFinalBlock is true.",
            )),
            None => Err(self.stop(
                "Expected depth to be zero at the end of the JSON payload. There is an open JSON object or array that should be closed.",
            )),
        }
    }

    /// A text, a number, `true`, `false` or `null`, read whole. `None`: one
    /// that no type can hold.
    fn scalar(&mut self) -> Result<Option<Value>, Refusal> {
        let from = self.at;
        match self.text[from] {
            b'"' => self.string(),
            b'-' | b'0'..=b'9' => self.number(),
            b't' => self.literal("true"),
            b'f' => self.literal("false"),
            b'n' => self.literal("null"),
            _ => Err(self.wrong("is an invalid start of a value.")),
        }?;
        Ok(serde_json::from_slice(&self.text[from..self.at]).ok())
    }

    fn literal(&mut self, word: &str) -> Result<(), Refusal> {
        let rest = &self.text[self.at..];
        let same = rest.iter().zip(word.bytes()).take_while(|(a, b)| **a == *b);
        let same = same.count();
        self.at += same;
        if same == word.len() {
            return Ok(());
        }
        let rest = String::from_utf8_lossy(rest);
        Err(self.stop(&format!(
            "'{rest}' is an invalid JSON literal. Expected the literal '{word}'."
        )))
    }

    fn string(&mut self) -> Result<(), Refusal> {
        self.at += 1;
        loop {
            match self.peek() {
                None => return Err(self.stop(NO_END_OF_STRING)),
                Some(b'"') => break,
                Some(b'\\') => self.escaped()?,
                Some(0..=0x1f) => {
                    let why = "is invalid within a JSON string. The string should be correctly escaped.";
                    return Err(self.wrong(why));
                }
                Some(_) => self.at += 1,
            }
        }
        self.at += 1;
        Ok(())
    }

    /// Past a backslash and what it escapes.
    fn escaped(&mut self) -> Result<(), Refusal> {
        self.at += 1;
        match self.peek() {
            None => return Ok(()),
            Some(b'u') => {}
            Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {
                self.at += 1;
                return Ok(());
            }
            Some(_) => {
                return Err(self.wrong(
                    "is an invalid escapable character within a JSON string. The string should be correctly escaped.",
                ))
            }
        }
        self.at += 1;
        for _ in 0..4 {
            match self.peek() {
                Some(b) if !b.is_ascii_hexdigit() => {
                    return Err(self.wrong(
                        "is not a hex digit following '\\u' within a JSON string. The string should be correctly escaped.",
                    ))
                }
                Some(_) => self.at += 1,
                None => {}
            }
        }
        Ok(())
    }

    /// One digit or more, after what makes them needed.
    fn digits(&mut self, after: &str) -> Result<(), Refusal> {
        match self.peek() {
            None => return Err(self.stop("Expected a digit ('0'-'9'), but instead reached end of data.")),
            Some(b) if !b.is_ascii_digit() => return Err(self.wrong(after)),
            Some(_) => {}
        }
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.at += 1;
        }
        Ok(())
    }

    fn number(&mut self) -> Result<(), Refusal> {
        // What may follow a number; the end of the text, when it stands alone.
        let ends = |b: Option<u8>| b.is_none_or(|b| b",}] \n\r\t/".contains(&b));
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        if self.peek() == Some(b'0') {
            self.at += 1;
            if let Some(digit @ b'0'..=b'9') = self.peek() {
                let digit = char::from(digit);
                return Err(self.stop(&format!("Invalid leading zero before '{digit}'.")));
            }
        } else {
            self.digits(AFTER_A_SIGN)?;
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            self.digits("is invalid within a number, immediately after a decimal point ('.'). Expected a digit ('0'-'9').")?;
            if !ends(self.peek()) && !matches!(self.peek(), Some(b'e' | b'E')) {
                return Err(self.wrong("is an invalid end of a number. Expected 'E' or 'e'."));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            self.digits(AFTER_A_SIGN)?;
        }
        match self.peek() {
            byte if !ends(byte) => Err(self.wrong(NO_DELIMITER)),
            None if self.depth > 0 => {
                let last = Self::shown(self.text[self.at - 1]);
                Err(self.stop(&format!("'{last}' {NO_DELIMITER}")))
            }
            _ => Ok(()),
        }
    }

    fn value(&mut self, kind: &Type) -> Read {
        let built = self.built.take();
        let opens = match self.next()? {
            b @ (b'{' | b'[') => b,
            _ => {
                return match self.scalar()? {
                    Some(value) => self.of_scalar(kind, built, value),
                    None if *kind == Type::Any => Ok(Value::Null),
                    None => Err(self.refuse(kind, built)),
                }
            }
        };
        if self.depth == DEPTH {
            let what = if opens == b'{' { "object" } else { "array" };
            return Err(self.stop(&format!(
                "The maximum configured depth of {DEPTH} has been exceeded. Cannot read next JSON {what}."
            )));
        }
        let of = match kind {
            Type::Nullable(of) => of,
            of => of,
        };
        if self.bodies.reads_ahead && self.bodies.is_scalar(of) {
            self.ahead()?;
        }
        self.depth += 1;
        self.at += 1;
        let any = self.any;
        self.any |= *of == Type::Any;
        let value = match (opens, of) {
            (b'[', Type::List(of) | Type::Array(of)) => self.list(of, false),
            (b'[', Type::Set(of)) => self.list(of, true),
            (b'[', Type::Any) => self.list(&Type::Any, false),
            (b'{', Type::Map(_) | Type::Any) => self.map(of),
            (b'{', Type::Pair) => self.pair(),
            (b'{', Type::Named(at)) => match &self.bodies.items[*at] {
                Item::Class { members, full, built } => self.class(of, members, built.then_some(*full)),
                Item::Enum { .. } => Err(self.refuse(kind, built)),
            },
            _ => Err(self.refuse(kind, built)),
        }?;
        self.any = any;
        self.depth -= 1;
        Ok(value)
    }

    /// What is wrong within the object or the list here, for a member that
    /// holds none. One that does not end is not looked into.
    fn ahead(&self) -> Result<(), Refusal> {
        let mut ahead = Reader {
            path: self.path.clone(),
            any: true,
            built: None,
            ..*self
        };
        let read = ahead.value(&Type::Any);
        let left = &self.text[ahead.at..];
        read.map(drop).or_else(|refusal| match left {
            b"" | b"," => Ok(()),
            _ => Err(refusal),
        })
    }

    /// What is within the brackets: `each` reads one, up to its end.
    fn within(
        &mut self,
        closes: u8,
        mut each: impl FnMut(&mut Self) -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        while self.next()? != closes {
            each(self)?;
            match self.next()? {
                b',' => {
                    let comma = self.at;
                    self.at += 1;
                    self.space();
                    if self.peek().is_none() {
                        // Right after the last byte, the place is before it.
                        if self.at == comma + 1 {
                            self.at = comma;
                        }
                        return Err(self.stop(
                            "Expected start of a property name or value, but instead reached end of data.",
                        ));
                    }
                }
                byte if byte == closes => {}
                b'}' | b']' => return Err(self.wrong("is invalid without a matching open.")),
                _ => return Err(self.wrong(AFTER_A_VALUE)),
            }
        }
        self.at += 1;
        Ok(())
    }

    /// The value of a member.
    fn step(&mut self, name: &str, kind: &Type) -> Read {
        let length = self.path.len();
        if !self.any {
            self.path += &if name.contains(special) {
                format!("['{name}']")
            } else {
                format!(".{name}")
            };
        }
        let value = self.value(kind)?;
        self.path.truncate(length);
        Ok(value)
    }

    /// `set`: a `HashSet`, which has each item once.
    fn list(&mut self, of: &Type, set: bool) -> Read {
        let length = self.path.len();
        let mut items = Vec::new();
        let place = |reader: &mut Self, at: usize| {
            if !reader.any {
                reader.path.truncate(length);
                reader.path += &format!("[{at}]");
            }
        };
        place(self, 0);
        self.within(b']', |reader| {
            let item = reader.value(of)?;
            if !set || !items.contains(&item) {
                items.push(item);
            }
            place(reader, items.len());
            Ok(())
        })?;
        self.path.truncate(length);
        Ok(Value::Array(items))
    }

    /// The next name of `of`, and the colon. One no text can hold, as half a
    /// surrogate pair, is an error but in an `object`.
    fn name_of_member(&mut self, of: &Type) -> Result<String, Refusal> {
        if self.next()? != b'"' {
            return Err(self.wrong("is an invalid start of a property name. Expected a '\"'."));
        }
        let from = self.at;
        self.string()?;
        // A byte that is no UTF-8 is passed over in a name.
        let name = String::from_utf8_lossy(&self.text[from..self.at]);
        let name: Option<String> = serde_json::from_str(&name).ok();
        self.space();
        match self.peek() {
            Some(b':') => self.at += 1,
            Some(_) => return Err(self.wrong("is invalid after a property name. Expected a ':'.")),
            None => return Err(self.stop("Expected a value, but instead reached end of data.")),
        }
        match name {
            Some(name) => Ok(name),
            None if *of == Type::Any => Ok(String::new()),
            None => Err(self.refuse(of, None)),
        }
    }

    /// An `object`, or a dictionary: an `ExpandoObject`, whose names are
    /// written in camel case.
    fn map(&mut self, whole: &Type) -> Read {
        let (of, camel) = match whole {
            Type::Map(of) => (&**of, true),
            any => (any, false),
        };
        let mut out = Map::new();
        self.within(b'}', |reader| {
            let name = reader.name_of_member(whole)?;
            let value = reader.step(&name, of)?;
            out.insert(if camel { lower_first(&name) } else { name }, value);
            Ok(())
        })?;
        Ok(Value::Object(out))
    }

    fn pair(&mut self) -> Read {
        let sent = self.map(&Type::Any)?;
        let part = |name: &str| {
            let (_, part) = sent
                .as_object()?
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))?;
            (part.is_string() || part.is_null()).then(|| part.clone())
        };
        match (part("key"), part("value")) {
            (Some(key), Some(value)) => Ok(json!({ "key": key, "value": value })),
            _ => Err(self.refuse(&Type::Pair, None)),
        }
    }

    fn class(&mut self, class: &Type, members: &[Member], built: Option<&'static str>) -> Read {
        let mut out = Map::new();
        self.within(b'}', |reader| {
            let name = reader.name_of_member(class)?;
            let member = members
                .iter()
                .find(|m| m.name == name)
                .or_else(|| members.iter().find(|m| m.name.eq_ignore_ascii_case(&name)));
            let (key, kind) = member.map_or((name.as_str(), &Type::Any), |m| (m.name, &m.kind));
            reader.built = built;
            let value = reader.step(&name, kind)?;
            out.insert(key.to_owned(), value);
            Ok(())
        })?;
        for member in members {
            if let Some(value) = member
                .left_out
                .as_ref()
                .filter(|v| !v.is_null() && !out.contains_key(member.name))
            {
                out.insert(member.name.to_owned(), value.clone());
            }
        }
        Ok(Value::Object(out))
    }

    fn of_scalar(&self, kind: &Type, built: Option<&str>, value: Value) -> Read {
        let refused = || Err(self.refuse(kind, built));
        let of = match kind {
            Type::Any => return Ok(value),
            Type::Nullable(_) | Type::Text | Type::List(_) | Type::Array(_) | Type::Set(_) | Type::Map(_)
                if value.is_null() =>
            {
                return Ok(value)
            }
            Type::Nullable(of) => of,
            of => of,
        };
        match (of, &value) {
            (Type::Bool, Value::Bool(_)) | (Type::Text, Value::String(_)) => Ok(value),
            (Type::Bool, Value::Number(n)) if self.bodies.numbers_are_bools => match n.as_i64() {
                Some(n @ (0 | 1)) => Ok((n == 1).into()),
                _ => refused(),
            },
            (Type::Int, _) => whole_number(&value)
                .filter(|n| i32::try_from(*n).is_ok())
                .map_or_else(refused, |n| Ok(n.into())),
            (Type::Uint, _) => whole_number(&value)
                .filter(|n| u32::try_from(*n).is_ok())
                .map_or_else(refused, |n| Ok(n.into())),
            (Type::Long, _) => whole_number(&value).map_or_else(refused, |n| Ok(n.into())),
            (Type::Real(_), Value::Number(_)) => Ok(value),
            (Type::Real(_), Value::String(text)) => match text.parse().ok().and_then(Number::from_f64) {
                Some(n) if text.ends_with(|c: char| c.is_ascii_digit()) => Ok(n.into()),
                _ => refused(),
            },
            // `STJTimeSpanConverter` and `STJUtcConverter`. What they throw is
            // not a JSON error, so the answer names no member.
            (Type::Span, Value::String(text)) if is_time_span(text) => Ok(value),
            (Type::Span, Value::String(_)) => Err(Refusal::unreadable()),
            (Type::Date, Value::String(text)) => unarr_core::net_date::parse_local(text)
                .map(|at| at.format("%Y-%m-%dT%H:%M:%SZ").to_string().into())
                .ok_or_else(Refusal::unreadable),
            (Type::Named(at), _) => match &self.bodies.items[*at] {
                Item::Class { .. } if value.is_null() => Ok(value),
                Item::Class { .. } => refused(),
                Item::Enum { members, .. } => match (&value, whole_number(&value)) {
                    (_, Some(number)) if i32::try_from(number).is_ok() => Ok(value_of_enum(members, number)),
                    (Value::String(text), _) => members
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case(text.trim()))
                        .map_or_else(refused, |(name, _)| Ok((*name).into())),
                    _ => refused(),
                },
            },
            _ => refused(),
        }
    }
}

/// Whether `TimeSpan.Parse` reads it: `[-]d` or `[-][d.]hh:mm[:ss[.fffffff]]`,
/// the days before a colon too when there are seconds.
fn is_time_span(text: &str) -> bool {
    let number = |s: &str, most: u32| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && s.parse().is_ok_and(|n: u32| n <= most)
    };
    let text = text.trim();
    let text = text.strip_prefix('-').unwrap_or(text);
    let mut parts: Vec<&str> = text.split(':').collect();
    if parts.len() == 1 {
        return number(text, 10_675_199);
    }
    if let Some((days, hours)) = parts[0].split_once('.') {
        parts.splice(..1, [days, hours]);
    } else if parts.len() < 4 {
        parts.insert(0, "0");
    }
    let (seconds, fraction) = match parts.get(3) {
        Some(last) => last.split_once('.').unwrap_or((last, "0")),
        None => ("0", "0"),
    };
    parts.len() <= 4
        && number(parts[0], 10_675_199)
        && number(parts[1], 23)
        && number(parts[2], 59)
        && number(seconds, 59)
        && fraction.len() <= 7
        && number(fraction, 9_999_999)
}

/// `ToString()` of a JSON value.
fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        value => value.to_string(),
    }
}

/// `ParseInt32` and `ParseDouble` of the originals: a comma is a point, and
/// an exponent is no number.
fn number_of(kind: &Type, value: &Value) -> Option<Value> {
    let text = text_of(value).trim().replace(',', ".");
    if *kind == Type::Int {
        return text.parse::<i32>().ok().map(Value::from);
    }
    let plain = text.bytes().all(|b| b.is_ascii_digit() || b"+-.".contains(&b));
    let number = text.parse::<f64>().ok().filter(|_| plain)?;
    // .NET writes 2.0 as 2.
    Some(if number.fract() == 0.0 && number.abs() < 1e15 {
        (number as i64).into()
    } else {
        number.into()
    })
}

/// A number without a fraction, or a text that is one.
fn whole_number(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use unarr_core::Personality::{Lidarr, Prowlarr, Radarr, Sonarr};

    use super::*;

    const ALL: [Personality; 4] = [Sonarr, Radarr, Lidarr, Prowlarr];

    fn read(personality: Personality, method: &str, path: &str, text: &str) -> Result<Value, Refusal> {
        of(personality)
            .read(method, path, text.as_bytes())
            .expect("an action of the table")
    }

    fn client(text: &str) -> Result<Value, Refusal> {
        read(Sonarr, "PUT", "/downloadclient/1", text)
    }

    /// Every word of the tables is one the reader knows: a name that is
    /// neither a type nor in the table would be read as anything at all.
    #[test]
    fn the_tables_name_every_type() {
        for text in [
            include_str!("bodies/sonarr.txt"),
            include_str!("bodies/radarr.txt"),
            include_str!("bodies/lidarr.txt"),
            include_str!("bodies/prowlarr.txt"),
        ] {
            let names: Vec<&str> = text.lines().filter_map(|l| l.split(' ').nth(1)).collect();
            for line in text.lines() {
                let words = line.split(' ').skip(3).filter(|w| *w != "json");
                let kinds: Vec<&str> = match line.split(' ').next() {
                    Some("type") => words.filter_map(|w| w.split(':').nth(1)).collect(),
                    Some("body") => words.collect(),
                    Some("command") => line.split(' ').skip(2).collect(),
                    Some("fields") => line
                        .split(' ')
                        .skip(2)
                        .filter_map(|w| w.split(':').nth(1))
                        .collect(),
                    Some("enum") => continue,
                    other => panic!("{other:?}"),
                };
                for kind in kinds {
                    let kind = kind
                        .split('=')
                        .next()
                        .unwrap()
                        .trim_matches(['[', ']', '(', ')', '<', '>', '{', '}', '?']);
                    assert!(kind.len() == 1 || names.contains(&kind), "{kind} in {line}");
                }
            }
        }
        for personality in ALL {
            assert!(of(personality).actions.len() > 30);
        }
    }

    #[test]
    fn a_value_of_another_type_is_refused_where_it_is() {
        for (body, member, kind, byte) in [
            (r#"{"priority": "abc"}"#, "$.priority", "System.Int32", 18),
            (r#"{"priority": 1.5}"#, "$.priority", "System.Int32", 16),
            (r#"{"priority": 2147483648}"#, "$.priority", "System.Int32", 23),
            (
                r#"{"priority": 99999999999999999999}"#,
                "$.priority",
                "System.Int32",
                33,
            ),
            (r#"{"priority": null}"#, "$.priority", "System.Int32", 17),
            (r#"{"priority": ""}"#, "$.priority", "System.Int32", 15),
            (r#"{"priority": [1]}"#, "$.priority", "System.Int32", 14),
            (r#"{"enable": "true"}"#, "$.enable", "System.Boolean", 17),
            (r#"{"Enable": 1}"#, "$.Enable", "System.Boolean", 12),
            (r#"{"name": 1}"#, "$.name", "System.String", 10),
            (
                r#"{"protocol": "zz"}"#,
                "$.protocol",
                "NzbDrone.Core.Indexers.DownloadProtocol",
                17,
            ),
            (
                r#"{"tags": 1}"#,
                "$.tags",
                "System.Collections.Generic.HashSet`1[System.Int32]",
                10,
            ),
            (r#"{"tags": [1, "x"]}"#, "$.tags[1]", "System.Int32", 16),
            (
                r#"{"fields": {}}"#,
                "$.fields",
                "System.Collections.Generic.List`1[Sonarr.Http.ClientSchema.Field]",
                12,
            ),
            (
                r#"{"fields": [{"order": "x"}]}"#,
                "$.fields[0].order",
                "System.Int32",
                25,
            ),
            (
                "[]",
                "$",
                "Sonarr.Api.V3.DownloadClient.DownloadClientResource",
                1,
            ),
            // Its constructor takes them.
            (
                r#"{"message": {"type": "zz"}}"#,
                "$.message.type",
                "NzbDrone.Core.ThingiProvider.ProviderMessage",
                25,
            ),
        ] {
            let message = format!(
                "The JSON value could not be converted to {kind}. Path: {member} | LineNumber: 0 | BytePositionInLine: {byte}."
            );
            assert_eq!(client(body), Err(Refusal(member.into(), message)), "{body}");
        }
        let Err(Refusal(_, message)) = client("{\n  \"enable\": true,\n  \"priority\": \"x\"\n}") else {
            panic!("read")
        };
        assert!(
            message.ends_with("LineNumber: 2 | BytePositionInLine: 17."),
            "{message}"
        );
    }

    #[test]
    fn what_the_originals_read_is_read_as_they_do() {
        let given = r#" {"Priority": "5", "NAME": "x", "protocol": " Torrent ", "tags": ["3", 4,],
            "fields": [{"name": "host", "value": 3000000000}], "mine": {"a": [1,]},} "#;
        let read = client(given).unwrap();
        assert_eq!(read["priority"], json!(5));
        assert_eq!(read["name"], json!("x"));
        assert_eq!(read["protocol"], json!("torrent"));
        assert_eq!(read["tags"], json!([3, 4]));
        assert_eq!(read["fields"][0]["value"], json!(3000000000_i64));
        assert_eq!(read["mine"], json!({"a": [1]}));
        assert!(read.get("Priority").is_none());
        let filter = self::read(
            Sonarr,
            "POST",
            "/customfilter",
            r#"{"filters": [{"Key": "a", "value": {"B": 1}}]}"#,
        )
        .unwrap();
        assert_eq!(filter["filters"], json!([{"key": "a", "value": {"B": 1}}]));
        // Left out: the default of the type, and nothing where it is null.
        assert_eq!(read["enable"], json!(false));
        assert!(read.get("id").is_none());
        assert!(read.get("implementation").is_none());
        assert_eq!(read["fields"][0]["privacy"], json!("normal"));
        // An enum by its number, also one that no member has.
        assert_eq!(
            client(r#"{"protocol": 2, "fields": []}"#).unwrap()["protocol"],
            json!("torrent")
        );
        assert_eq!(
            client(r#"{"protocol": "1", "fields": []}"#).unwrap()["protocol"],
            json!("usenet")
        );
        assert_eq!(
            client(r#"{"protocol": 9, "fields": []}"#).unwrap()["protocol"],
            json!(9)
        );
    }

    /// As Cleanuparr sends its searches: the names of the C# class.
    #[test]
    fn a_command_is_read_as_its_own_class() {
        let command = |personality, text: &str| read(personality, "POST", "/command", text);
        let album = command(Lidarr, r#"{"Name":"AlbumSearch","AlbumIds":[7],"ArtistId":0}"#).unwrap();
        assert_eq!(album["name"], json!("AlbumSearch"));
        assert_eq!(album["albumIds"], json!([7]));
        let movies = command(Radarr, r#"{"Name":"moviessearch","MovieIds":["3",4,]}"#).unwrap();
        assert_eq!(movies["movieIds"], json!([3, 4]));
        let season = command(
            Sonarr,
            r#"{"Name":"SeasonSearch","SeriesId":5,"SeasonNumber":2,"SearchType":1}"#,
        )
        .unwrap();
        assert_eq!(
            (&season["seriesId"], &season["seasonNumber"]),
            (&json!(5), &json!(2))
        );
        let import = command(
            Sonarr,
            r#"{"NAME":"ManualImport","ImportMode":"Move","Files":[{"Path":"/a","Quality":{"Revision":{}}}]}"#,
        )
        .unwrap();
        assert_eq!(import["importMode"], json!("move"));
        assert_eq!(import["files"][0]["path"], json!("/a"));
        assert_eq!(import["files"][0]["quality"]["revision"]["version"], json!(1));
        // What its class sets by a `set` of its own is not set when left out.
        let refresh = command(Sonarr, r#"{"name":"RefreshSeries"}"#).unwrap();
        assert_eq!(refresh["seriesIds"], json!([]));
        assert!(refresh.get("seriesId").is_none() && refresh.get("sendUpdatesToClient").is_none());
        assert_eq!(
            command(Sonarr, r#"{"name":"RefreshSeries","SeriesId":3}"#).unwrap()["seriesId"],
            json!(3)
        );
        // No class: Unarr's own, and what no application knows.
        assert_eq!(
            command(Sonarr, r#"{"Name":"BacklogSearch"}"#).unwrap()["name"],
            json!("BacklogSearch")
        );
        for (body, member) in [
            (r#"{"name": 1}"#, "$.name"),
            (r#"{"name": "SeriesSearch", "SeriesId": "x"}"#, "$.SeriesId"),
            (r#"{"name": "EpisodeSearch", "episodeIds": 1}"#, "$.episodeIds"),
        ] {
            let refused = command(Sonarr, body);
            assert!(
                matches!(&refused, Err(Refusal(at, _)) if at == member),
                "{body}: {refused:?}"
            );
        }
    }

    /// What a constructor sets, and what can be null.
    #[test]
    fn a_member_left_out_has_its_default() {
        let movie = read(Radarr, "PUT", "/movie/1", "{}").unwrap();
        assert_eq!(movie["monitored"], json!(true));
        assert_eq!(movie["minimumAvailability"], json!("released"));
        assert_eq!(movie["qualityProfileId"], json!(0));
        // The editor changes what it is given, and nothing else.
        let edit = read(Sonarr, "PUT", "/series/editor", r#"{"seriesIds": [1]}"#).unwrap();
        for member in [
            "monitored",
            "qualityProfileId",
            "seriesType",
            "monitorNewItems",
            "seasonFolder",
        ] {
            assert!(edit.get(member).is_none(), "{member}");
        }
        assert_eq!(edit["moveFiles"], json!(false));
        let file = read(
            Sonarr,
            "PUT",
            "/episodefile/1",
            r#"{"quality": {"revision": {}}}"#,
        )
        .unwrap();
        assert_eq!(
            file["quality"]["revision"],
            json!({"version": 1, "real": 0, "isRepack": false})
        );
    }

    #[test]
    fn dates_are_read_as_dotnet_reads_them() {
        let added = |text: &str| read(Radarr, "PUT", "/movie/1", &json!({ "added": text }).to_string());
        assert_eq!(
            added("2026-10-02T10:00:00+02:00").unwrap()["added"],
            json!("2026-10-02T08:00:00Z")
        );
        assert_eq!(
            added("Fri, 02 Oct 2026 08:00:00 GMT").unwrap()["added"],
            json!("2026-10-02T08:00:00Z")
        );
        assert_eq!(
            added("zz"),
            Err(Refusal(String::new(), "The supplied value is invalid.".into()))
        );
    }

    /// The fields of a provider, as `SchemaBuilder.ReadFromSchema` sets them.
    #[test]
    fn every_field_of_the_recorded_schemas_has_its_type() {
        use crate::schemas::{all, SchemaKind};
        use unarr_core::model::ProviderKind::*;
        for personality in ALL {
            let providers = [
                Indexer,
                DownloadClient,
                Notification,
                ImportList,
                Metadata,
                Application,
                IndexerProxy,
            ];
            let conditions = [
                SchemaKind::CustomFormatSpecification,
                SchemaKind::AutoTaggingSpecification,
            ];
            for kind in providers.map(SchemaKind::Provider).into_iter().chain(conditions) {
                for schema in all(personality, kind) {
                    let of_provider = schema["configContract"].as_str();
                    let settings = of_provider.or(schema["implementation"].as_str()).unwrap();
                    let known = of(personality).settings.iter().find(|(s, _)| *s == settings);
                    let (_, known) = known.unwrap_or_else(|| panic!("{personality:?} {settings}"));
                    for field in schema["fields"].as_array().unwrap() {
                        assert!(
                            known.iter().any(|m| field["name"] == m.name),
                            "{settings} {field}"
                        );
                    }
                }
            }
        }
        for indexer in ["Cardigann", "Newznab", "Torznab", "FileList"] {
            let settings = format!("{indexer}Settings");
            let (_, known) = of(Prowlarr)
                .settings
                .iter()
                .find(|(s, _)| *s == settings)
                .unwrap();
            for field in unarr_core::prowlarr::indexers::settings_fields(indexer).unwrap() {
                assert!(
                    known.iter().any(|m| field["name"] == m.name),
                    "{settings} {field}"
                );
            }
        }
    }

    #[test]
    fn a_field_is_read_by_the_type_of_its_setting() {
        let field = |settings: &str, name: &str, value: Value| of(Sonarr).field(settings, name, value);
        for (sent, held) in [
            (json!(8080), json!(8080)),
            (json!(" 8080 "), json!(8080)),
            (json!("x"), json!(0)),
            (json!(1.5), json!(0)),
            (json!(3_000_000_000_i64), json!(0)),
            (json!(true), json!(0)),
            (json!({}), json!(0)),
            (Value::Null, json!(0)),
        ] {
            assert_eq!(field("SabnzbdSettings", "port", sent.clone()), Ok(held), "{sent}");
        }
        for (sent, held) in [
            (json!("1,5"), json!(1.5)),
            (json!(2.0), json!(2)),
            (json!("1e3"), Value::Null),
            (json!(""), Value::Null),
        ] {
            assert_eq!(
                field("TorznabSettings", "seedCriteria.seedRatio", sent.clone()),
                Ok(held),
                "{sent}"
            );
        }
        for (sent, held) in [
            (json!([5030, 5040]), json!([5030, 5040])),
            (json!("5030, 5040,"), json!([5030, 5040])),
            (json!(5030), json!([5030])),
            (Value::Null, json!([])),
        ] {
            assert_eq!(
                field("NewznabSettings", "categories", sent.clone()),
                Ok(held),
                "{sent}"
            );
        }
        for sent in [
            json!("x"),
            json!(["5030"]),
            json!([1.5]),
            json!([null]),
            json!({}),
            json!(true),
        ] {
            let refused = field("NewznabSettings", "categories", sent.clone()).unwrap_err();
            assert!(
                refused.contains("IEnumerable`1[System.Int32]"),
                "{sent}: {refused}"
            );
        }
        assert_eq!(
            field("NtfySettings", "topics", json!("a, b")),
            Ok(json!(["a", "b"]))
        );
        assert!(field("NtfySettings", "topics", json!([1])).is_err());
        assert_eq!(field("SabnzbdSettings", "host", Value::Null), Ok(Value::Null));
        assert!(field("SabnzbdSettings", "host", json!(5)).is_err());
        assert_eq!(field("SabnzbdSettings", "useSsl", Value::Null), Ok(json!(false)));
        assert!(field("SabnzbdSettings", "useSsl", json!("true")).is_err());
        assert_eq!(
            of(Prowlarr).field("SabnzbdSettings", "useSsl", json!(1)),
            Ok(json!(true))
        );
        let headers = |value: Value| field("WebhookSettings", "headers", value);
        assert_eq!(
            headers(json!([{"Key": "a", "value": "b"}])),
            Ok(json!([{"key": "a", "value": "b"}]))
        );
        assert!(headers(json!([{"key": "a"}])).is_err());
        assert!(headers(json!("a")).is_err());
    }

    #[test]
    fn time_spans_are_read_as_dotnet_reads_them() {
        for text in [
            "00:15:00",
            "6",
            "1.02:03",
            "1.02:03:04.1234567",
            "1:02:03:04",
            "-0:05",
            " 12:00 ",
        ] {
            assert!(is_time_span(text), "{text}");
        }
        for text in [
            "",
            "zz",
            "24:00",
            "00:60",
            "1:2:3:4:5",
            "1.2.3:04",
            "00:00:00.12345678",
            ":",
            "5:",
            "1.5",
        ] {
            assert!(!is_time_span(text), "{text}");
        }
    }

    /// The messages, the members and the places as the originals give them.
    #[test]
    fn what_is_not_json_is_refused_where_the_originals_stop() {
        const OPEN: &str = "Expected depth to be zero at the end of the JSON payload. There is an open JSON object or array that should be closed.";
        const NONE: &str = "The input does not contain any JSON tokens. Expected the input to start with a valid JSON token, when isFinalBlock is true.";
        const CUT: &str = "Expected start of a property name or value, but instead reached end of data.";
        const NAME: &str = "is an invalid start of a property name. Expected a '\"'.";
        const VALUE: &str = "is an invalid start of a value.";
        let cases = [
            (" ", "$", NONE, 1),
            ("zz", "$", &format!("'z' {VALUE}"), 0),
            ("{", "$", OPEN, 1),
            (r#"{"tags": [1"#, "$.tags[0]", &format!("'1' {NO_DELIMITER}"), 11),
            (r#"{"tags": [1 "#, "$.tags[1]", OPEN, 12),
            (r#"{"name": "#, "$.name", OPEN, 9),
            (
                r#"{"name""#,
                "$",
                "Expected a value, but instead reached end of data.",
                7,
            ),
            (r#"{"name": "a""#, "$", OPEN, 12),
            (r#"{"name": "a"#, "$.name", NO_END_OF_STRING, 11),
            (r#"{"name": "a","#, "$", CUT, 12),
            (r#"{"name": "a", "#, "$", CUT, 14),
            ("{name: 1}", "$", &format!("'n' {NAME}"), 1),
            ("{'name': 1}", "$", &format!("''' {NAME}"), 1),
            (r#"{"name": "a",,}"#, "$", &format!("',' {NAME}"), 13),
            (
                r#"{"name" 1}"#,
                "$",
                "'1' is invalid after a property name. Expected a ':'.",
                8,
            ),
            (r#"{"name": }"#, "$.name", &format!("'}}' {VALUE}"), 9),
            (
                r#"{"name": "a" "b": 1}"#,
                "$",
                &format!("'\"' {AFTER_A_VALUE}"),
                13,
            ),
            (
                r#"{"name": "a"]"#,
                "$",
                "']' is invalid without a matching open.",
                12,
            ),
            (
                r#"{"tags": [1}"#,
                "$.tags[1]",
                "'}' is invalid without a matching open.",
                11,
            ),
            (
                "{} {}",
                "$",
                "'{' is invalid after a single JSON value. Expected end of data.",
                3,
            ),
            ("{/* a */}", "$", &format!("'/' {AFTER_A_VALUE}"), 1),
            (
                r#"{"tags": [1,/**/2]}"#,
                "$.tags[1]",
                &format!("'/' {VALUE}"),
                12,
            ),
            (
                r#"{"enable": tru}"#,
                "$.enable",
                "'tru}' is an invalid JSON literal. Expected the literal 'true'.",
                14,
            ),
            (r#"{"enable": True}"#, "$.enable", &format!("'T' {VALUE}"), 11),
            (
                r#"{"priority": 01}"#,
                "$.priority",
                "Invalid leading zero before '1'.",
                14,
            ),
            (r#"{"priority": -}"#, "$.priority", &format!("'}}' {AFTER_A_SIGN}"), 14),
            (r#"{"priority": 1x}"#, "$.priority", &format!("'x' {NO_DELIMITER}"), 14),
            (
                r#"{"priority": 1.5x}"#,
                "$.priority",
                "'x' is an invalid end of a number. Expected 'E' or 'e'.",
                16,
            ),
            (
                r#"{"name": "\q"}"#,
                "$.name",
                "'q' is an invalid escapable character within a JSON string. The string should be correctly escaped.",
                11,
            ),
            (
                r#"{"name": "\u00g0"}"#,
                "$.name",
                "'g' is not a hex digit following '\\u' within a JSON string. The string should be correctly escaped.",
                14,
            ),
            (
                "{\"name\": \"a\tb\"}",
                "$.name",
                "'0x09' is invalid within a JSON string. The string should be correctly escaped.",
                11,
            ),
            // A member the class does not have is passed over whole.
            (
                r#"{"mine": {"a": [1, zz]}}"#,
                "$.mine",
                &format!("'z' {VALUE}"),
                19,
            ),
        ];
        for (body, member, what, byte) in cases {
            let message = format!("{what} Path: {member} | LineNumber: 0 | BytePositionInLine: {byte}.");
            assert_eq!(client(body), Err(Refusal(member.into(), message)), "{body}");
        }
        // JSON, but deeper than the originals read.
        let deep = format!("{{\"mine\": {}{}}}", "[".repeat(40), "]".repeat(40));
        let message = "The maximum configured depth of 32 has been exceeded. Cannot read next JSON array. Path: $.mine | LineNumber: 0 | BytePositionInLine: 40.";
        assert_eq!(client(&deep), Err(Refusal("$.mine".into(), message.into())));
        // What stands before the body counts.
        let refused = client("\n {").unwrap_err().1;
        assert!(
            refused.ends_with("LineNumber: 1 | BytePositionInLine: 2."),
            "{refused}"
        );
    }

    /// A set counts an item once, and a name a path cannot hold as it is
    /// stands in brackets.
    #[test]
    fn a_path_is_written_as_the_originals_write_it() {
        let path = |text: &str| client(text).unwrap_err().0;
        assert_eq!(path(r#"{"tags": [1, 1, zz]}"#), "$.tags[1]");
        for name in ["a b", "a.b", "a'b", "a[0]"] {
            assert_eq!(path(&format!(r#"{{"{name}": zz}}"#)), format!("$['{name}']"));
        }
        let half = read(Sonarr, "POST", "/tag", r#"{"\ud800": 1}"#).unwrap_err();
        let message = "The JSON value could not be converted to Sonarr.Api.V3.Tags.TagResource. Path: $ | LineNumber: 0 | BytePositionInLine: 10.";
        assert_eq!(half, Refusal("$".into(), message.into()));
        assert!(of(Sonarr)
            .read("PUT", "/downloadclient/1", b"{\"\xff\": 1}")
            .unwrap()
            .is_ok());
        // An `object` may have it.
        assert!(client(r#"{"mine": {"\ud800": 1}}"#).is_ok());
    }

    /// .NET 10 finds what is wrong within an object before it finds that the
    /// member holds none.
    #[test]
    fn a_newer_runtime_reads_ahead() {
        let refused = |personality, text: &str| read(personality, "POST", "/command", text).unwrap_err().1;
        let broken = r#"{"message": {"type": zz}}"#;
        let within =
            "'z' is an invalid start of a value. Path: $.message | LineNumber: 0 | BytePositionInLine: 21.";
        let whole = "The JSON value could not be converted to System.String. Path: $.message | LineNumber: 0 | BytePositionInLine: 13.";
        for (personality, message) in [
            (Sonarr, whole),
            (Lidarr, whole),
            (Radarr, within),
            (Prowlarr, within),
        ] {
            assert_eq!(refused(personality, broken), message, "{personality:?}");
            // One that does not end is not looked into.
            for text in [
                r#"{"message": {"type": 1"#,
                r#"{"message": {"type": 1,"#,
                r#"{"message": {}}"#,
            ] {
                assert_eq!(refused(personality, text), whole, "{personality:?} {text}");
            }
        }
    }

    #[test]
    fn the_action_is_found_by_method_and_path() {
        assert!(of(Sonarr).action("PUT", "/series/12").is_some());
        let path = |method: &str, path: &str| of(Sonarr).action(method, path).map(|a| a.path);
        assert_eq!(path("PUT", "/series/editor"), Some("/series/editor"));
        assert_eq!(path("PUT", "/config/host"), Some("/config/host/{id}"));
        assert!(of(Sonarr).plain("PUT", "/series/12") && !of(Sonarr).plain("POST", "/tag"));
        // By the attribute of the action: Radarr's `openapi.json` does not tell.
        assert!(of(Radarr).plain("PUT", "/movie/12") && !of(Radarr).plain("POST", "/tag"));
        assert!(
            of(Radarr).plain("PUT", "/remotepathmapping/1")
                && !of(Radarr).plain("POST", "/remotepathmapping")
        );
        assert!(of(Sonarr).action("GET", "/series/12").is_none());
        assert!(of(Sonarr)
            .action("POST", "/notification/action/startoauth")
            .is_some());
        assert_eq!(
            read(
                Prowlarr,
                "PUT",
                "/config/host/1",
                r#"{"sslPort": 1, "enableSsl": 1}"#
            )
            .unwrap()["enableSsl"],
            json!(true)
        );
    }
}
