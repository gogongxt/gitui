use std::{env, path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
	let output = Command::new("git").args(args).output().ok()?;
	if !output.status.success() {
		return None;
	}
	let text = String::from_utf8(output.stdout).ok()?;
	Some(text.lines().next()?.to_owned())
}

fn git_version() -> Option<String> {
	if !Path::new(".git").exists() {
		return None;
	}

	// Commits normally update the branch ref, not HEAD. In linked
	// worktrees the two files live in different Git directories.
	let branch = git(&["symbolic-ref", "-q", "HEAD"]);
	for name in ["HEAD", "refs/tags", "packed-refs", "index"]
		.into_iter()
		.chain(branch.as_deref())
	{
		if let Some(path) = git(&["rev-parse", "--git-path", name]) {
			if Path::new(&path).exists() {
				println!("cargo:rerun-if-changed={path}");
			}
		}
	}
	git(&["describe", "--tags", "--always", "--dirty"])
}

fn main() {
	println!("cargo:rerun-if-changed=build.rs");
	println!("cargo:rerun-if-env-changed=BUILD_GIT_COMMIT_ID");
	println!("cargo:rerun-if-env-changed=GITUI_RELEASE");
	let version = env::var("GITUI_RELEASE")
		.ok()
		.filter(|tag| tag.starts_with('v'))
		.or_else(|| {
			env::var("BUILD_GIT_COMMIT_ID")
				.ok()
				.map(|id| id.chars().take(7).collect())
		})
		.or_else(git_version)
		.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
	let name = version.strip_prefix('v').unwrap_or(&version);
	println!("cargo:rustc-env=GITUI_BUILD_NAME={name}");
}
