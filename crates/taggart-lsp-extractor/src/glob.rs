//! The globs test runners and `tsconfig.json` name files with, over
//! `/`-separated paths: `**` for any number of directories, `*` and `?`
//! within a name, `{a,b}` for either, and `!(a|b)` for anything but those
//! (minimatch's extglob, as Karma reads it).

/// Whether `path` matches `pattern`. A leading `./` on either is ignored.
pub fn matches(pattern: &str, path: &str) -> bool {
    let path: Vec<&str> = path.trim_start_matches("./").split('/').filter(|s| !s.is_empty()).collect();
    expand(pattern.trim_start_matches("./")).iter().any(|p| {
        let segs: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
        segments(&segs, &path)
    })
}

/// `{a,b}` written out, innermost first.
fn expand(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else { return vec![pattern.to_string()] };
    let mut depth = 0;
    let mut close = None;
    let mut commas = Vec::new();
    for (i, c) in pattern[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + i);
                    break;
                }
            }
            ',' if depth == 1 => commas.push(open + i),
            _ => {}
        }
    }
    let Some(close) = close else { return vec![pattern.to_string()] };
    let mut cuts = vec![open];
    cuts.extend(commas);
    cuts.push(close);
    let (head, tail) = (&pattern[..open], &pattern[close + 1..]);
    cuts.windows(2).flat_map(|w| expand(&format!("{head}{}{tail}", &pattern[w[0] + 1..w[1]]))).collect()
}

fn segments(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|i| segments(rest, &path[i..])),
        Some((p, rest)) => path.split_first().is_some_and(|(s, tail)| name(&p.chars().collect::<Vec<_>>(), &s.chars().collect::<Vec<_>>()) && segments(rest, tail)),
    }
}

/// One path segment against one pattern segment.
fn name(p: &[char], s: &[char]) -> bool {
    match p.split_first() {
        None => s.is_empty(),
        Some(('*', rest)) => (0..=s.len()).any(|i| name(rest, &s[i..])),
        Some(('?', rest)) => !s.is_empty() && name(rest, &s[1..]),
        Some(('!', rest)) if rest.first() == Some(&'(') => {
            let Some(close) = rest.iter().position(|c| *c == ')') else { return literal(p, s) };
            let alternatives: Vec<Vec<char>> = rest[1..close].split(|c| *c == '|').map(<[char]>::to_vec).collect();
            let after = &rest[close + 1..];
            (0..=s.len()).any(|i| !alternatives.iter().any(|a| name(a, &s[..i])) && name(after, &s[i..]))
        }
        Some(_) => literal(p, s),
    }
}

fn literal(p: &[char], s: &[char]) -> bool {
    !s.is_empty() && p[0] == s[0] && name(&p[1..], &s[1..])
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn globs_match_as_karma_reads_them() {
        assert!(matches("./test/unit/x/spec/**/*spec.js", "test/unit/x/spec/a/b/pick.spec.js"));
        assert!(matches("test/unit/x/spec/**/*spec.js", "test/unit/x/spec/top.spec.js"), "`**` may be no directories");
        assert!(!matches("test/unit/x/spec/**/*spec.js", "test/unit/x/spec/a/helper.js"));
        assert!(matches("./CDN Content/Views/*.js", "CDN Content/Views/pickorder.js"));
        assert!(!matches("./CDN Content/Views/*.js", "CDN Content/Views/sub/pickorder.js"), "`*` stays within a name");
        assert!(matches("./Global CDN Content/Scripts/!(*rum).js", "Global CDN Content/Scripts/app.js"));
        assert!(!matches("./Global CDN Content/Scripts/!(*rum).js", "Global CDN Content/Scripts/datadog-rum.js"));
        assert!(matches("src/{a,b}/*.ts", "src/b/x.ts") && !matches("src/{a,b}/*.ts", "src/c/x.ts"));
        assert!(matches("lib/?.js", "lib/a.js") && !matches("lib/?.js", "lib/ab.js"));
    }
}
