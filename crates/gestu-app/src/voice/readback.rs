//! Read the answer painted on screen. Button payloads, form values, IDs,
//! callback instructions and code are not part of spoken output.
use crate::ui::dynamic_ui::{GestuUiNode as Node, parse_gestu_ui};

fn collect(node: &Node, out: &mut Vec<String>) {
    match node {
        Node::Card {
            title, children, ..
        } => {
            out.extend(title.iter().cloned());
            for child in children {
                collect(child, out);
            }
        }
        Node::Row { children, .. }
        | Node::Column { children, .. }
        | Node::Grid { children, .. }
        | Node::List {
            items: children, ..
        } => {
            for child in children {
                collect(child, out);
            }
        }
        Node::Text { value, .. }
        | Node::Heading { text: value, .. }
        | Node::Quote { text: value, .. }
        | Node::Alert { message: value, .. } => out.push(value.clone()),
        Node::Stat { label, value, .. }
        | Node::KeyValue {
            key: label, value, ..
        } => out.push(format!("{label} {value}")),
        Node::Choice { label, options, .. } => {
            out.extend(label.iter().cloned());
            out.extend(options.iter().map(|o| o.label.clone()));
        }
        _ => {}
    }
}

pub(super) fn visible_reply(raw: &str) -> Option<String> {
    if !raw.contains("```") && !raw.contains("~~~") {
        return None;
    }
    let mut lines = raw.lines();
    let mut out = Vec::new();
    let mut changed = false;
    while let Some(line) = lines.next() {
        let start = line.trim_start();
        let Some(fence) = ["```", "~~~"].into_iter().find(|f| start.starts_with(f)) else {
            out.push(line.to_string());
            continue;
        };
        let ui = start[fence.len()..].trim().eq_ignore_ascii_case("gestu-ui");
        let block = lines
            .by_ref()
            .take_while(|s| s.trim() != fence)
            .collect::<Vec<_>>()
            .join("\n");
        if !ui {
            out.extend([line.to_string(), block, fence.to_string()]);
            continue;
        }
        changed = true;
        if let Some(card) = parse_gestu_ui(&block) {
            let mut visible = Vec::new();
            collect(&card, &mut visible);
            visible.retain(|s| !s.trim().is_empty());
            visible.dedup();
            if !visible.is_empty() {
                out.extend(visible);
                continue;
            }
        }
        out.push("There’s an interactive card in Chat.".into());
    }
    changed.then(|| out.join("\n"))
}

pub(super) fn speak_directly(text: &str, card: bool) -> bool {
    (card || text.lines().any(|line| line.trim_start().starts_with("> ")))
        && text.chars().take(1501).count() <= 1500
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn speaks_visible_card_body_once_and_ignores_actions() {
        let reply = r#"Draft only.
```gestu-ui
{"type":"card","children":[{"type":"text","value":"Meet Thursday at seven in the library.","style":"body"},{"type":"button","label":"Copy","action":{"type":"copy_to_clipboard","text":"Hidden payload"}}]}
```
Nothing was sent."#;
        let clean = visible_reply(reply).unwrap();
        assert_eq!(
            clean,
            "Draft only.\nMeet Thursday at seven in the library.\nNothing was sent."
        );
        assert!(speak_directly(&clean, true));
        assert!(visible_reply("Plain answer.").is_none());
        assert!(
            !visible_reply("```gestu-ui\n{bad json")
                .unwrap()
                .contains("bad json")
        );
    }
}
