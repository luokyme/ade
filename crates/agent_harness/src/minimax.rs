use std::path::PathBuf;

use crate::acp::AcpAgent;
use crate::{HarnessId, PermissionMode, ReasoningLevel};

pub static MINIMAX_CODE: AcpAgent = AcpAgent {
    id: HarnessId::MinimaxCode,
    name: "MiniMax Code",
    program: "mcode",
    args: &["acp"],
    executable_env: "MCODE_EXECUTABLE",
    install_paths,
    searched: "searched PATH, ~/.minimax-code/bin, ~/.local/bin, /opt/homebrew/bin and \
               /usr/local/bin; set MCODE_EXECUTABLE to override",
    update_args: &["update"],
    // MiniMax Code's `mode` is plan/default; permissions are a separate config option.
    mode_option: "_permission",
    modes: &[
        (PermissionMode::Ask, "default"),
        (PermissionMode::Auto, "auto"),
        (PermissionMode::FullAccess, "bypassPermissions"),
    ],
    steers_mid_turn: true,
    sign_in_hint: i18n::n!(
        "MiniMax Code isn't signed in. Run `mcode login` in a terminal to sign in, then try again."
    ),
    command_output: as_is,
    reasoning_levels: &[
        ReasoningLevel::Low,
        ReasoningLevel::Medium,
        ReasoningLevel::High,
        ReasoningLevel::XHigh,
        ReasoningLevel::Max,
    ],
    lists_model,
};

/// Model ids look like `m:minimax:MiniMax-M4:v:thinking`. Over ACP, MiniMax Code 0.8 also offers a
/// `v:` variant without thinking for models whose thinking is always on, and every prompt on it
/// fails with "Invalid model reasoning", so only variants with thinking are listed.
fn lists_model(model: &str) -> bool {
    model
        .rsplit_once(":v:")
        .is_none_or(|(_, variant)| variant == "thinking")
}

fn install_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = crate::executable::home_dir() {
        paths.push(home.join(".minimax-code").join("bin").join("mcode"));
        paths.push(home.join(".local").join("bin").join("mcode"));
    }
    paths.push(PathBuf::from("/opt/homebrew/bin/mcode"));
    paths.push(PathBuf::from("/usr/local/bin/mcode"));
    paths
}

fn as_is(text: &str) -> &str {
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_variants_with_thinking_are_listed() {
        assert!(super::lists_model("m:minimax:MiniMax-M4:v:thinking"));
        assert!(!super::lists_model("m:minimax:MiniMax-M4:v:"));
        assert!(super::lists_model("custom-model"));
    }
}
