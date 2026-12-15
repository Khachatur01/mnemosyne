#[derive(Debug, thiserror::Error)]
pub enum OkfError {
    #[error("the document has no frontmatter block")]
    MissingFrontmatter,
    #[error("the frontmatter block is not closed with `---`")]
    UnterminatedFrontmatter,
    #[error("the frontmatter is not valid YAML: {0}")]
    InvalidYaml(#[from] serde_yaml_ng::Error),
    #[error("the frontmatter has no `type`")]
    MissingType,
}
