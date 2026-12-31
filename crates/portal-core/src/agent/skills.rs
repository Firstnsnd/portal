//! # Skills (user-authored snippets as agent tools)
//!
//! The user's saved snippets surface to the model as skills: the prompt
//! lists each snippet's name, description, command template and declared
//! `{{parameters}}`, and the `run_skill` tool resolves a name and expands
//! the parameters before parking on the same command-approval dialog as
//! `run_command`. This module owns only the prompt block; resolution and
//! expansion live on [`crate::config::Snippet`] and
//! [`crate::config::resolve_snippet_command`].

use crate::config::Snippet;

/// Per-skill cap on the rendered command template (a snippet library is
/// unbounded user data; the prompt block must not balloon).
const MAX_TEMPLATE_CHARS: usize = 200;
/// Cap on how many skills the block lists.
const MAX_SKILLS: usize = 40;

/// Render the Skills prompt block: one bullet per snippet with the name the
/// model addresses, its optional description, the raw command template and
/// the declared parameters. Empty slice → empty string (skills are disabled
/// for the turn).
pub fn prompt_block(skills: &[Snippet]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        "\n\nSkills the user saved (run them with the `run_skill` tool; the user \
         confirms every run in a dialog before anything executes):\n",
    );
    for skill in skills.iter().take(MAX_SKILLS) {
        s.push_str(&format!("- name: {}\n", skill.name.trim()));
        let description = skill.description.trim();
        if !description.is_empty() {
            s.push_str(&format!("  description: {description}\n"));
        }
        s.push_str(&format!(
            "  command: {}\n",
            truncate_template(&skill.command)
        ));
        let params = skill.param_names();
        match params.as_slice() {
            [] => {}
            [single] => s.push_str(&format!("  params: {{{{{single}}}}}\n")),
            many => {
                let rendered: Vec<String> = many.iter().map(|p| format!("{{{{{p}}}}}")).collect();
                s.push_str(&format!("  params: {}\n", rendered.join(", ")));
            }
        }
    }
    if skills.len() > MAX_SKILLS {
        s.push_str(&format!(
            "- … ({} more skills not listed; ask the user)\n",
            skills.len() - MAX_SKILLS
        ));
    }
    s
}

/// One-line truncated template: newlines become spaces (snippets may embed
/// line continuations) and the result is hard-capped with an ellipsis.
fn truncate_template(command: &str) -> String {
    let single_line: String = command
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let single_line = single_line.trim();
    if single_line.chars().count() <= MAX_TEMPLATE_CHARS {
        return single_line.to_string();
    }
    let truncated: String = single_line.chars().take(MAX_TEMPLATE_CHARS).collect();
    format!("{truncated} …")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str, command: &str, description: &str) -> Snippet {
        Snippet {
            id: "1".into(),
            name: name.into(),
            command: command.into(),
            group: String::new(),
            description: description.into(),
        }
    }

    #[test]
    fn empty_slice_renders_no_block() {
        assert_eq!(prompt_block(&[]), "");
    }

    #[test]
    fn block_lists_name_description_template_and_params() {
        let skills = vec![skill(
            "deploy",
            "deploy {{host}} --tag {{tag}}",
            "Ships the app to a host",
        )];
        let block = prompt_block(&skills);
        assert!(block.contains("run_skill"), "{block}");
        assert!(block.contains("name: deploy"), "{block}");
        assert!(
            block.contains("description: Ships the app to a host"),
            "{block}"
        );
        assert!(
            block.contains("command: deploy {{host}} --tag {{tag}}"),
            "{block}"
        );
        assert!(
            block.contains("{{host}}") && block.contains("{{tag}}"),
            "{block}"
        );
    }

    #[test]
    fn descriptionless_skills_omit_the_line() {
        let skills = vec![skill("df", "df -h", "")];
        let block = prompt_block(&skills);
        assert!(!block.contains("description:"), "{block}");
    }

    #[test]
    fn long_templates_truncate_and_newlines_collapse() {
        let skills = vec![skill(
            "long",
            &format!("echo {} one two three", "x".repeat(220)),
            "",
        )];
        let block = prompt_block(&skills);
        assert!(block.contains("…"), "{block}");
        let line = block.lines().find(|l| l.starts_with("  command:")).unwrap();
        assert!(line.chars().count() < 240, "{line}");
    }

    #[test]
    fn block_caps_skill_count() {
        let skills: Vec<Snippet> = (0..MAX_SKILLS + 5)
            .map(|i| skill(&format!("s{i}"), "echo", ""))
            .collect();
        let block = prompt_block(&skills);
        assert_eq!(
            block.matches("name: s").count(),
            MAX_SKILLS,
            "only MAX_SKILLS entries render"
        );
        assert!(block.contains("more skills not listed"), "{block}");
    }
}
