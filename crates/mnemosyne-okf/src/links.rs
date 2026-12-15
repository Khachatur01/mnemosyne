/// Targets of `[[wikilinks]]` in a Markdown body, in order of appearance.
/// A `[[target|label]]` or `[[target#heading]]` link yields just `target`.
pub fn extract_links(body: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut rest = body;
    while let Some(open) = rest.find("[[") {
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("]]") else {
            break;
        };
        let inner = &after_open[..close];
        if !inner.contains('\n') {
            let target = inner.split(['|', '#']).next().unwrap_or_default().trim();
            if !target.is_empty() {
                targets.push(target.to_owned());
            }
        }
        rest = &after_open[close + 2..];
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::extract_links;

    #[test]
    fn finds_plain_aliased_and_heading_links() {
        let body = "See [[people/sam]], [[projects/atlas|Atlas]] and [[notes/a#intro]].";
        assert_eq!(
            extract_links(body),
            ["people/sam", "projects/atlas", "notes/a"]
        );
    }

    #[test]
    fn ignores_unclosed_and_empty_links() {
        assert!(extract_links("[[ ]] and [[open").is_empty());
    }
}
