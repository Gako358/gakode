use std::sync::LazyLock;

use fancy_regex::Regex;
use gakode_contracts::CommandDef;

static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$(ARGUMENTS|ARGS|ARG([0-9]+)|([0-9]+))").expect("placeholder regex is valid")
});

pub fn expand_command(def: &CommandDef, args: &str) -> String {
    let words: Vec<&str> = args.split_whitespace().collect();
    let mut out = String::with_capacity(def.body.len());
    let mut last = 0;
    for capture in PLACEHOLDER.captures_iter(&def.body) {
        let Ok(capture) = capture else { continue };
        let whole = capture.get(0).expect("group 0 is always present");
        out.push_str(&def.body[last..whole.start()]);
        let name = capture.get(1).expect("group 1 is always present").as_str();
        let replacement = if name == "ARGUMENTS" || name == "ARGS" {
            args.to_string()
        } else {
            let index = capture
                .get(2)
                .or_else(|| capture.get(3))
                .expect("a numbered placeholder has a digit group")
                .as_str()
                .parse::<usize>()
                .unwrap_or(0);
            index
                .checked_sub(1)
                .and_then(|i| words.get(i))
                .copied()
                .unwrap_or("")
                .to_string()
        };
        out.push_str(&replacement);
        last = whole.end();
    }
    out.push_str(&def.body[last..]);
    out
}
