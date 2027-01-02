//! The system prompt: the server owner's template with this server's rules and actions filled in.

use super::offered_actions;
use crate::model::GuildPreferences;

const ACTIONS_PLACEHOLDER: &str = "<|ALLOWED_ACTIONS_INJECT|>";
const RULES_PLACEHOLDER: &str = "<|SERVER_RULES_INJECT|>";

/// What the model is told about a channel that has no guidelines of its own.
pub const NO_CHANNEL_GUIDELINES: &str = "No specific guidelines.";

/// A server's own rules or channel guidelines, or the fallback text if it has none.
pub fn text_or<'a>(stored: Option<&'a str>, generic: &'a str) -> &'a str {
    stored
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(generic)
}

pub fn system_prompt(template: &str, server_rules: &str, preferences: &GuildPreferences) -> String {
    let actions: Vec<String> = offered_actions(preferences)
        .map(|kind| format!("\"{kind}\""))
        .collect();
    // The rules go in last, so that a placeholder written in them stays as it is.
    template
        .replace(ACTIONS_PLACEHOLDER, &actions.join(" | "))
        .replace(RULES_PLACEHOLDER, server_rules)
}

#[cfg(test)]
mod tests {
    use serenity::model::id::GuildId;

    use super::*;
    use crate::model::ActionType;

    fn preferences() -> GuildPreferences {
        GuildPreferences::new(GuildId::new(1))
    }

    #[test]
    fn fills_in_the_actions_and_the_rules() {
        let template = "May: <|ALLOWED_ACTIONS_INJECT|>\nRules:\n<|SERVER_RULES_INJECT|>";
        assert_eq!(
            system_prompt(template, "Be kind.", &preferences()),
            "May: \"null\" | \"warn\" | \"delete\" | \"timeout\" | \"kick\" | \"ban\"\n\
             Rules:\nBe kind."
        );
    }

    #[test]
    fn disabled_actions_are_not_listed() {
        let mut preferences = preferences();
        for kind in ActionType::TOGGLEABLE {
            preferences.set_allowed(kind, false);
        }
        assert_eq!(
            system_prompt(ACTIONS_PLACEHOLDER, "", &preferences),
            "\"null\""
        );
        preferences.set_allowed(ActionType::Kick, true);
        assert_eq!(
            system_prompt(ACTIONS_PLACEHOLDER, "", &preferences),
            "\"null\" | \"kick\""
        );
    }

    #[test]
    fn placeholders_inside_the_rules_are_not_expanded() {
        let rules = format!("Never write {ACTIONS_PLACEHOLDER} or {RULES_PLACEHOLDER}");
        assert_eq!(
            system_prompt(RULES_PLACEHOLDER, &rules, &preferences()),
            rules
        );
    }

    #[test]
    fn the_bundled_prompt_has_both_placeholders() {
        let template = include_str!("../../resources/system_prompt.md");
        let prompt = system_prompt(template, "RULES-MARKER", &preferences());
        assert!(prompt.contains("RULES-MARKER"));
        assert!(prompt.contains("Actions this server allows: \"null\" | \"warn\""));
        assert!(!prompt.contains("<|"));
    }

    #[test]
    fn blank_stored_text_falls_back_to_the_generic_one() {
        assert_eq!(text_or(Some("own"), "generic"), "own");
        assert_eq!(text_or(Some(" \n"), "generic"), "generic");
        assert_eq!(text_or(None, "generic"), "generic");
    }
}
