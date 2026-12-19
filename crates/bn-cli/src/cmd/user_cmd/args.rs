use std::iter::Peekable;
use std::str::Chars;

/// Picker input is an argument list, not a program. Expand simple variables without
/// interpreting their contents a second time or executing command substitutions.
pub(super) fn split(line: &str) -> Result<Vec<String>, String> {
    let mut chars = line.chars().peekable();
    let mut args = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    while let Some(c) = chars.next() {
        match c {
            c if quote == Some(c) => quote = None,
            _ if quote == Some('\'') => word.push(c),
            '"' | '\'' if quote.is_none() => quote = Some(c),
            '\\' => {
                let next = chars.next().ok_or("trailing escape in arguments")?;
                if quote == Some('"') && !matches!(next, '"' | '\\' | '$' | '`') {
                    word.push('\\');
                }
                word.push(next);
            }
            '$' if chars.peek() == Some(&'(') => {
                return Err("command substitutions are not supported; quote literal text".into())
            }
            '`' => {
                return Err("command substitutions are not supported; quote literal text".into())
            }
            '$' => variable(&mut chars, &mut word)?,
            '~' if !started && matches!(chars.peek(), None | Some('/' | ' ' | '\t')) => {
                word.push_str(&std::env::var("HOME").unwrap_or_else(|_| "~".into()));
            }
            c if quote.is_none() && c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut word));
                    started = false;
                }
                continue;
            }
            _ => word.push(c),
        }
        started = true;
    }
    if quote.is_some() {
        return Err("unclosed quote in arguments".into());
    }
    if started {
        args.push(word);
    }
    Ok(args)
}

fn variable(chars: &mut Peekable<Chars<'_>>, word: &mut String) -> Result<(), String> {
    let braced = chars.next_if_eq(&'{').is_some();
    if !braced
        && !chars
            .peek()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
    {
        word.push('$');
        return Ok(());
    }
    let mut name = String::new();
    while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_') {
        name.push(c);
    }
    if braced && (name.is_empty() || chars.next() != Some('}')) {
        return Err("expected ${NAME} in arguments".into());
    }
    if let Ok(value) = std::env::var(name) {
        word.push_str(&value);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn typed_arguments_preserve_boundaries_without_executing_substitutions() {
        let _lock = bn_core::test_support::env_lock();
        let _home = bn_core::test_support::EnvGuard::set("HOME", "/example user");
        assert_eq!(
            super::split(r#"-n "two words" "" -- echo 'a b' a\ b "${HOME}/src" '$HOME'"#).unwrap(),
            [
                "-n",
                "two words",
                "",
                "--",
                "echo",
                "a b",
                "a b",
                "/example user/src",
                "$HOME"
            ]
        );
        assert!(super::split("").unwrap().is_empty());
        assert!(super::split("\"unclosed").is_err());
        assert!(super::split("$(date)").is_err());
    }
}
