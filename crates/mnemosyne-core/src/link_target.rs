//! Wikilink targets. The full form names the space first:
//! `[[family/people/sam]]`. A link whose first segment is not a space
//! (`[[people/sam]]`, `[[sam]]`) names something in the linking entry's own
//! space; such links are still read, and can be rewritten to the full form.

use crate::space::SpaceId;

/// Where a wikilink points: a space and a path (or bare name) inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkTarget<'a> {
    pub space: SpaceId,
    pub path: &'a str,
    /// The link named its space (the full form).
    pub explicit: bool,
}

/// Reads `target` as written in an entry of `own_space`; `is_space` says
/// which space ids exist.
pub fn resolve_link_target<'a>(
    target: &'a str,
    own_space: &SpaceId,
    is_space: impl Fn(&str) -> bool,
) -> LinkTarget<'a> {
    let target = target
        .trim()
        .trim_start_matches("./")
        .trim_start_matches('/');
    if let Some((first, rest)) = target.split_once('/')
        && !rest.trim().is_empty()
        && is_space(first)
        && let Ok(space) = SpaceId::new(first)
    {
        return LinkTarget {
            space,
            path: rest.trim(),
            explicit: true,
        };
    }
    LinkTarget {
        space: own_space.clone(),
        path: target,
        explicit: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_segment_names_a_space_only_when_it_is_one() {
        let home = SpaceId::new("home").unwrap();
        let spaces = |id: &str| ["home", "family"].contains(&id);
        let full = resolve_link_target("family/people/sam", &home, spaces);
        assert_eq!(
            (full.space.as_str(), full.path, full.explicit),
            ("family", "people/sam", true)
        );
        let own = resolve_link_target("home/people/sam", &home, spaces);
        assert_eq!(
            (own.space.as_str(), own.path, own.explicit),
            ("home", "people/sam", true)
        );
        for relative in ["people/sam", "sam", "family", "unknown/sam"] {
            let target = resolve_link_target(relative, &home, spaces);
            assert_eq!(
                (target.space.as_str(), target.path, target.explicit),
                ("home", relative, false)
            );
        }
    }
}
