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

/// Resolves an older saved id like `m:minimax:MiniMax-M4:v:thinking` to the catalog's newer
/// `<provider>/<name>` id (or `<provider>/<name>#thinking`), so saved capsules and chats
/// survive MiniMax Code changing the shape of its model ids.
pub fn migrated_model<'a>(models: &'a [crate::Model], saved: &str) -> Option<&'a crate::Model> {
    let routed = saved.strip_prefix("m:")?.split_once(':')?.1;
    let (name, variant) = routed
        .rsplit_once(":v:")
        .map_or((routed, None), |(name, variant)| (name, Some(variant)));
    let mut named = Vec::new();
    let mut exact = None;
    for model in models {
        let candidate = model
            .id
            .rsplit_once('/')
            .map_or(model.id.as_str(), |(_, name)| name);
        let (candidate_name, candidate_variant) = candidate
            .split_once('#')
            .map_or((candidate, None), |(name, variant)| (name, Some(variant)));
        if candidate_name != name {
            continue;
        }
        if candidate_variant == variant {
            exact = Some(model);
        }
        named.push(model);
    }
    exact.or_else(|| (named.len() == 1).then(|| named[0]))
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

    #[test]
    fn renamed_model_ids_resolve_to_catalog_ids() {
        let variants = |ids: &[&str]| -> Vec<crate::Model> {
            ids.iter()
                .map(|id| crate::Model {
                    id: (*id).to_owned(),
                    label: (*id).to_owned(),
                    description: None,
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                })
                .collect()
        };
        let models = variants(&[
            "minimax/MiniMax-M4",
            "minimax/DeepSeek-Flash",
            "minimax/MiniMax-M3#none-thinking",
            "minimax/MiniMax-M3#thinking",
        ]);
        let migrated = |saved: &str| super::migrated_model(&models, saved).map(|model| model.id.as_str());
        assert_eq!(
            migrated("m:minimax:DeepSeek-Flash:v:thinking"),
            Some("minimax/DeepSeek-Flash")
        );
        assert_eq!(
            migrated("m:minimax:MiniMax-M4:v:thinking"),
            Some("minimax/MiniMax-M4")
        );
        assert_eq!(
            migrated("m:minimax:MiniMax-M3:v:thinking"),
            Some("minimax/MiniMax-M3#thinking")
        );
        assert_eq!(migrated("m:minimax:MiniMax-M3:v:"), None);
        assert_eq!(migrated("m:minimax:MiniMax-M5:v:thinking"), None);
        assert_eq!(migrated("minimax/DeepSeek-Flash"), None);
    }
}
