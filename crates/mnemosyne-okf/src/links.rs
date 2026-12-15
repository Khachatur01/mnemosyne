//! Wikilinks: `[[target]]`, `[[target|label]]`, `[[target#heading]]`. Links
//! inside fenced code blocks and inline code are text, not links.

/// The link targets in `body`, in order.
pub fn extract_links(body: &str) -> Vec<String> {
    let mut targets = Vec::new();
    rewrite_links(body, |target| {
        targets.push(target.to_owned());
        None
    });
    targets
}

/// Rewrites link targets: `rewrite` gets each target (without label or
/// heading) and returns its replacement, or `None` to keep it. Labels,
/// headings and everything outside links stay as written.
pub fn rewrite_links(body: &str, mut rewrite: impl FnMut(&str) -> Option<String>) -> String {
    let mut output = String::with_capacity(body.len());
    let mut fence: Option<&str> = None;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let marker = ["```", "~~~"]
            .into_iter()
            .find(|marker| trimmed.starts_with(marker));
        match (fence, marker) {
            (None, Some(marker)) => {
                fence = Some(marker);
                output.push_str(line);
                continue;
            }
            (Some(open), Some(marker)) if open == marker => {
                fence = None;
                output.push_str(line);
                continue;
            }
            (Some(_), _) => {
                output.push_str(line);
                continue;
            }
            (None, None) => {}
        }
        rewrite_line(line, &mut output, &mut rewrite);
    }
    output
}

fn rewrite_line(line: &str, output: &mut String, rewrite: &mut impl FnMut(&str) -> Option<String>) {
    let mut rest = line;
    loop {
        let code = rest.find('`');
        let link = rest.find("[[");
        match (code, link) {
            // Inline code comes first: copy it whole, closed or not.
            (Some(code), link) if link.is_none_or(|link| code < link) => {
                let after = &rest[code + 1..];
                let end = after
                    .find('`')
                    .map_or(rest.len(), |close| code + 1 + close + 1);
                output.push_str(&rest[..end]);
                rest = &rest[end..];
            }
            (_, Some(open)) => {
                output.push_str(&rest[..open]);
                let after_open = &rest[open + 2..];
                let Some(close) = after_open.find("]]") else {
                    output.push_str(&rest[open..]);
                    return;
                };
                let inner = &after_open[..close];
                let target_end = inner.find(['|', '#']).unwrap_or(inner.len());
                let target = inner[..target_end].trim();
                output.push_str("[[");
                match (target.is_empty(), rewrite_if_link(target, rewrite)) {
                    (false, Some(replacement)) => {
                        output.push_str(&replacement);
                        output.push_str(&inner[target_end..]);
                    }
                    _ => output.push_str(inner),
                }
                output.push_str("]]");
                rest = &after_open[close + 2..];
            }
            _ => {
                output.push_str(rest);
                return;
            }
        }
    }
}

fn rewrite_if_link(
    target: &str,
    rewrite: &mut impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    if target.is_empty() {
        None
    } else {
        rewrite(target)
    }
}

#[cfg(test)]
mod tests {
    use super::{extract_links, rewrite_links};

    #[test]
    fn finds_plain_aliased_and_heading_links() {
        let body = "See [[people/sam]], [[projects/atlas|Atlas]] and [[notes/a#intro]].";
        assert_eq!(
            extract_links(body),
            ["people/sam", "projects/atlas", "notes/a"]
        );
    }

    #[test]
    fn ignores_unclosed_empty_and_code_links() {
        assert!(extract_links("[[ ]] and [[open").is_empty());
        let body = "`[[inline/code]]` and\n```\n[[fenced/code]]\n```\nbut [[real/link]]";
        assert_eq!(extract_links(body), ["real/link"]);
    }

    #[test]
    fn rewrites_targets_and_keeps_labels_headings_and_code() {
        let body = "[[sam|Sam]] met [[notes/a#intro]] and `[[sam]]`.\n```\n[[sam]]\n```\n";
        let rewritten = rewrite_links(body, |target| Some(format!("home/{target}")));
        assert_eq!(
            rewritten,
            "[[home/sam|Sam]] met [[home/notes/a#intro]] and `[[sam]]`.\n```\n[[sam]]\n```\n"
        );
        assert_eq!(
            rewrite_links(body, |_| None),
            body,
            "nothing changes when nothing is rewritten"
        );
    }
}
