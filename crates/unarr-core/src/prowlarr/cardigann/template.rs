//! `CardigannBase.ApplyGoTemplateText`: the subset of Go's templates the
//! definitions use, done as the original does it, by regular expressions
//! applied in turn (`re_replace`, `join`, the logic functions, `if`,
//! `range`, then the variables). Its quirks are kept: each step collects
//! its matches on the text as it was before the step and replaces every
//! occurrence of each match, an `if` needs an `else`, a missing variable
//! is an error.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use fancy_regex::{Captures, Regex};

use crate::parser::netregex::{NetCaptures, NetRegex};
use crate::sync::Recover;

/// A template variable's value, as the original's dictionary holds it.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Text(String),
    /// A list of strings (`List<string>`, `string[]`).
    List(Vec<String>),
    /// The query's categories (`int[]`).
    Ints(Vec<i32>),
}

impl Value {
    /// `variables[x] as string`.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Text(t) => Some(t),
            _ => None,
        }
    }

    /// `ToString()`, as the variables step writes a value.
    fn display(&self) -> Option<String> {
        match self {
            Value::Null => None,
            Value::Text(t) => Some(t.clone()),
            Value::List(_) => Some("System.Collections.Generic.List`1[System.String]".into()),
            Value::Ints(_) => Some("System.Int32[]".into()),
        }
    }
}

impl From<Option<String>> for Value {
    fn from(v: Option<String>) -> Value {
        v.map_or(Value::Null, Value::Text)
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Value {
        Value::Text(v.to_string())
    }
}

/// The variables of a template.
pub type Vars = HashMap<String, Value>;

/// The text a value takes through a modifier (`WebUtility.UrlEncode` for
/// search paths).
pub type Modifier = fn(&str) -> String;

fn key_error(key: &str) -> String {
    format!("The given key '{key}' was not present in the dictionary.")
}

fn get<'a>(vars: &'a Vars, key: &str) -> Result<&'a Value, String> {
    vars.get(key).ok_or_else(|| key_error(key))
}

static RE_REPLACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\{\{\s*re_replace\s+(\..+?)\s+"(.*?)"\s+"(.*?)"\s*\}\}"#).unwrap());
static JOIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\{\{\s*join\s+(\..+?)\s+"(.*?)"\s*\}\}"#).unwrap());
static LOGIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\b(and|or|eq|ne)(?:\s+(\(?\.[^\)\s]+\)?|"[^"]+")){2,}"#).unwrap());
static LOGIC_PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\s+(\(?\.[^\)\s]+\)?|"[^"]+")"#).unwrap());
static IF_ELSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\{\s*if\s*(.+?)\s*\}\}(.*?)\{\{\s*else\s*\}\}(.*?)\{\{\s*end\s*\}\}").unwrap()
});
static RANGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\{\s*range\s*(((?<index>\$.+?),)((\s*(?<element>.+?)\s*(:=)\s*)))?(?<variable>.+?)\s*\}\}(?<prefix>.*?)\{\{\.\}\}(?<postfix>.*?)\{\{end\}\}").unwrap()
});
static VARIABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\{\s*(\..+?)\s*\}\}").unwrap());

fn matches<'t>(re: &Regex, text: &'t str) -> Vec<Captures<'t, str>> {
    re.captures_iter(text).filter_map(Result::ok).collect()
}

fn group<'t>(c: &Captures<'t, str>, i: usize) -> &'t str {
    c.get(i).map_or("", |m| m.as_str())
}

fn named<'t>(c: &Captures<'t, str>, name: &str) -> &'t str {
    c.name(name).map_or("", |m| m.as_str())
}

/// .NET's `Regex.Replace` with a replacement pattern (`$1`, `${name}`,
/// `$$`, `$&`), groups numbered the .NET way (unnamed ones first).
pub fn regex_replace(re: &NetRegex, input: &str, replacement: &str) -> String {
    re.replace_all_with(input, |caps| {
        let mut out = String::new();
        expand(caps, replacement, &mut out);
        out
    })
}

fn expand(caps: &NetCaptures<'_, '_>, replacement: &str, out: &mut String) {
    let bytes = replacement.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'$' {
                out.push('$');
                i += 2;
                continue;
            }
            if next.is_ascii_digit() {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                // .NET takes the longest number naming an existing group.
                let mut end = j;
                while end > i + 1 {
                    let n: usize = replacement[i + 1..end].parse().unwrap_or(usize::MAX);
                    if n < caps.group_count() {
                        out.push_str(caps.numbered(n).unwrap_or(""));
                        i = end;
                        break;
                    }
                    end -= 1;
                }
                if end == i + 1 {
                    out.push('$');
                    i += 1;
                }
                continue;
            }
            if next == b'{' {
                if let Some(close) = replacement[i + 2..].find('}') {
                    let name = &replacement[i + 2..i + 2 + close];
                    let found = match name.parse::<usize>() {
                        Ok(n) if n < caps.group_count() => Some(caps.numbered(n).unwrap_or("")),
                        Ok(_) => None,
                        Err(_) => caps.has_group(name).then(|| caps.value(name).unwrap_or("")),
                    };
                    if let Some(v) = found {
                        out.push_str(v);
                        i += 3 + close;
                        continue;
                    }
                }
            }
            if next == b'&' {
                out.push_str(caps.whole());
                i += 2;
                continue;
            }
        }
        let ch = replacement[i..].chars().next().expect("a char");
        out.push(ch);
        i += ch.len_utf8();
    }
}

/// .NET regexes the definitions write, compiled with fancy-regex.
pub fn dotnet_regex(pattern: &str) -> Result<Arc<NetRegex>, String> {
    // The definitions' patterns are a few thousand texts, each matched
    // against every row: compiled once (the original's `Regex` cache).
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<NetRegex>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(re) = cache.lock().recover().get(pattern) {
        return Ok(re.clone());
    }
    let re = Arc::new(
        NetRegex::new(pattern, false)
            .or_else(|_| NetRegex::verbatim(pattern))
            .map_err(|e| format!("Invalid pattern '{pattern}': {e}"))?,
    );
    let mut held = cache.lock().recover();
    if held.len() >= 4096 {
        held.clear();
    }
    held.insert(pattern.to_string(), re.clone());
    Ok(re)
}

/// `ApplyGoTemplateText(template, variables, modifier)`.
pub fn apply(template: &str, vars: &Vars, modifier: Option<Modifier>) -> Result<String, String> {
    if template.trim().is_empty() || !template.contains("{{") {
        return Ok(template.to_string());
    }
    let modify = |s: String| -> String {
        match modifier {
            Some(m) => m(&s),
            None => s,
        }
    };
    let mut template = template.to_string();

    // re_replace
    let original = template.clone();
    for c in matches(&RE_REPLACE, &original) {
        let (all, variable, pattern, newvalue) = (group(&c, 0), group(&c, 1), group(&c, 2), group(&c, 3));
        let re = dotnet_regex(pattern)?;
        let input = match get(vars, variable)? {
            Value::Null => String::new(),
            Value::Text(t) => t.clone(),
            _ => return Err(cast_error(variable)),
        };
        let expanded = modify(regex_replace(&re, &input, newvalue));
        template = template.replace(all, &expanded);
    }

    // join
    let original = template.clone();
    for c in matches(&JOIN, &original) {
        let (all, variable, delimiter) = (group(&c, 0), group(&c, 1), group(&c, 2));
        let expanded = match get(vars, variable)? {
            Value::List(items) => items.join(delimiter),
            Value::Null => return Err("Value cannot be null. (Parameter 'values')".into()),
            _ => return Err(cast_error(variable)),
        };
        template = template.replace(all, &modify(expanded));
    }

    // and, or, eq, ne: matched again from the start after each, so that
    // they nest.
    while let Some(m) = LOGIC.captures(template.as_str()).ok().flatten() {
        if super::budget::expired() {
            return Err(super::budget::EXPIRED.into());
        }
        let whole = m.get(0).expect("group 0");
        let start = whole.start();
        let mut length = whole.end() - start;
        let name = group(&m, 1).to_string();
        // Each parameter and where it starts.
        let mut params: Vec<(String, usize)> = Vec::new();
        let mut pos = start + name.len();
        while pos < whole.end() {
            let Some(p) = LOGIC_PARAM.captures(&template[pos..whole.end()]).ok().flatten() else {
                break;
            };
            let g = p.get(1).expect("group 1");
            params.push((
                g.as_str().trim_matches(|c| c == '(' || c == ')').to_string(),
                pos + g.start(),
            ));
            pos += p.get(0).expect("group 0").end();
        }
        let mut result = String::new();
        match name.as_str() {
            "and" | "or" => {
                params.retain(|(p, _)| !p.starts_with('"'));
                let is_and = name == "and";
                for (param, _) in &params {
                    result = param.clone();
                    let empty = get(vars, param)?.as_text().is_none_or(|t| t.trim().is_empty());
                    if empty == is_and {
                        break;
                    }
                }
            }
            _ => {
                let want_equal = name == "eq";
                if params.len() > 2 {
                    length = params[2].1 - start;
                }
                let mut values: Vec<Option<String>> = Vec::new();
                for (param, _) in params.iter().take(2) {
                    let v = if param.starts_with('"') {
                        Some(param.trim_matches('"').to_string())
                    } else {
                        get(vars, param)?.as_text().map(str::to_string)
                    };
                    if !values.contains(&v) {
                        values.push(v);
                    }
                }
                let equal = values.len() == 1;
                result = if equal == want_equal { ".True" } else { ".False" }.to_string();
            }
        }
        template.replace_range(start..start + length, &result);
    }

    // if ... else ... end
    let original = template.clone();
    for c in matches(&IF_ELSE, &original) {
        let (all, condition, on_true, on_false) = (group(&c, 0), group(&c, 1), group(&c, 2), group(&c, 3));
        if !condition.starts_with('.') {
            return Err(format!(
                "CardigannIndexer: Condition operation '{condition}' not implemented"
            ));
        }
        let state = match get(vars, condition)? {
            Value::Null => false,
            Value::Text(t) => !t.trim().is_empty(),
            Value::List(l) => !l.is_empty(),
            Value::Ints(l) => !l.is_empty(),
        };
        template = template.replace(all, if state { on_true } else { on_false });
    }

    // range
    let original = template.clone();
    for c in matches(&RANGE, &original) {
        let all = group(&c, 0);
        let index = named(&c, "index");
        let variable = named(&c, "variable");
        let (prefix, postfix) = (named(&c, "prefix"), named(&c, "postfix"));
        let items = match get(vars, variable)? {
            Value::List(items) => items,
            Value::Null => return Err("Object reference not set to an instance of an object.".into()),
            _ => return Err(cast_error(variable)),
        };
        let index_replace = format!("{{{{{index}}}}}");
        let mut expanded = String::new();
        for (i, value) in items.iter().enumerate() {
            let value = modify(value.clone());
            if !index.trim().is_empty() {
                let n = i.to_string();
                expanded.push_str(&prefix.replace(&index_replace, &n));
                expanded.push_str(&value);
                expanded.push_str(&postfix.replace(&index_replace, &n));
            } else {
                expanded.push_str(prefix);
                expanded.push_str(&value);
                expanded.push_str(postfix);
            }
        }
        template = template.replace(all, &expanded);
    }

    // variables
    let original = template.clone();
    for c in matches(&VARIABLE, &original) {
        let (all, variable) = (group(&c, 0), group(&c, 1));
        let value = get(vars, variable)?.display();
        let value = match (value, modifier) {
            (Some(v), Some(m)) => m(&v),
            (Some(v), None) => v,
            (None, _) => String::new(),
        };
        template = template.replace(all, &value);
    }
    Ok(template)
}

fn cast_error(variable: &str) -> String {
    format!("Unable to cast the value of '{variable}'.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vars {
        let mut v = Vars::new();
        v.insert(".Config.sitelink".into(), "https://somesite.com/".into());
        v.insert(".True".into(), "True".into());
        v.insert(".False".into(), Value::Null);
        v.insert(".Today.Year".into(), "2026".into());
        v.insert(
            ".Categories".into(),
            Value::List(vec!["tv".into(), "movies".into()]),
        );
        v
    }

    // ApplyGoTemplateTextFixture.
    #[test]
    fn range_statements() {
        let v = vars();
        for (t, want) in [
            ("{{ range .Categories}}&categories[]={{.}}{{end}}", "&categories[]=tv&categories[]=movies"),
            ("{{ range $i, $e := .Categories}}&categories[{{$i}}]={{.}}{{end}}", "&categories[0]=tv&categories[1]=movies"),
            (
                "{{ range $index, $element := .Categories}}&categories[{{$index}}]={{.}}+postIndex[{{$index}}]{{end}}",
                "&categories[0]=tv+postIndex[0]&categories[1]=movies+postIndex[1]",
            ),
        ] {
            assert_eq!(apply(t, &v, None).unwrap(), want, "{t}");
        }
    }

    #[test]
    fn re_replace_join_variables_and_if() {
        let mut v = vars();
        v.insert(".Query.Keywords".into(), "abc def".into());
        assert_eq!(
            apply(
                "{{ re_replace .Query.Keywords \"[^a-zA-Z0-9]+\" \"%\" }}",
                &v,
                None
            )
            .unwrap(),
            "abc%def"
        );
        assert_eq!(
            apply("{{ join .Categories \", \" }}", &v, None).unwrap(),
            "tv, movies"
        );
        assert_eq!(apply("{{ .Today.Year }}", &v, None).unwrap(), "2026");
        assert_eq!(apply("{{if .False }}0{{else}}1{{end}}", &v, None).unwrap(), "1");
        assert_eq!(apply("{{if .True }}0{{else}}1{{end}}", &v, None).unwrap(), "0");
    }

    #[test]
    fn logic_functions_nest_and_missing_keys_fail() {
        let mut v = vars();
        v.insert(".Query.Q".into(), "x".into());
        v.insert(".Empty".into(), "".into());
        assert_eq!(
            apply("{{ if or .Empty .Query.Q }}y{{ else }}n{{ end }}", &v, None).unwrap(),
            "y"
        );
        assert_eq!(
            apply("{{ if and .Query.Q .Empty }}y{{ else }}n{{ end }}", &v, None).unwrap(),
            "n"
        );
        assert_eq!(
            apply("{{ if eq .Query.Q \"x\" }}y{{ else }}n{{ end }}", &v, None).unwrap(),
            "y"
        );
        assert_eq!(
            apply("{{ if ne .Query.Q \"x\" }}y{{ else }}n{{ end }}", &v, None).unwrap(),
            "n"
        );
        assert_eq!(
            apply(
                "{{ if and (eq .Query.Q \"x\") (ne .Query.Q \"y\") }}y{{ else }}n{{ end }}",
                &v,
                None
            )
            .unwrap(),
            "y"
        );
        assert!(apply("{{ .Config.nothing }}", &v, None).is_err());
    }

    #[test]
    fn dotnet_classes() {
        let re = dotnet_regex(r##"[\[!"#$%&'()*+,\-.\/:;<=>?@[\]^_`{|}~]"##).unwrap();
        assert_eq!(regex_replace(&re, "a[b]c-d", " "), "a b c d");
        assert!(dotnet_regex("[a&&b]").unwrap().is_match("&"));
        assert!(dotnet_regex("[]a]").unwrap().is_match("]"));
        let re = dotnet_regex(r"T[\s-_]?(\d)").unwrap();
        assert_eq!(regex_replace(&re, "T-1 T_2 T 3", "$1"), "1 2 3");
    }

    #[test]
    fn dotnet_blocks() {
        let re = dotnet_regex(r"([\p{IsCJKUnifiedIdeographs}\W]+)").unwrap();
        assert_eq!(regex_replace(&re, "a 中文 b", "."), "a.b");
        assert!(dotnet_regex(r"\p{IsCyrillic}+").unwrap().is_match("Привет"));
    }

    #[test]
    fn groups_are_numbered_the_dotnet_way() {
        // Unnamed groups first: `$1` is `(\d+)`, not the named year.
        let re = dotnet_regex(r"(?<y>\d{4})-(\d+)").unwrap();
        assert_eq!(regex_replace(&re, "2026-12", "$1/${y}"), "12/2026");
        assert_eq!(regex_replace(&re, "2026-12", "$2|${z}|$&"), "2026|${z}|2026-12");
        // A balancing group, which only the pattern as written carries.
        let balanced = dotnet_regex(r"\(((?>[^()]+|(?<o>)\(|(?<-o>)\))*(?(o)(?!)))\)$").unwrap();
        assert_eq!(regex_replace(&balanced, "x (a (b) c)", "[$1]"), "x [a (b) c]");
        // The same pattern is compiled once.
        assert!(Arc::ptr_eq(&re, &dotnet_regex(r"(?<y>\d{4})-(\d+)").unwrap()));
    }

    #[test]
    fn dotnet_replacement_patterns() {
        let re = dotnet_regex(r"(\d+)-(?<b>\w)").unwrap();
        assert_eq!(regex_replace(&re, "12-a 3-b", "$2${b}$1$$"), "aa12$ bb3$");
    }
}
