pub struct GitContext {
    pub is_git_repo: bool,
}

pub fn collect_git_context(cwd: &str) -> GitContext {
    use std::path::Path;

    GitContext {
        is_git_repo: Path::new(cwd)
            .ancestors()
            .any(|p| p.join(".git").exists()),
    }
}
