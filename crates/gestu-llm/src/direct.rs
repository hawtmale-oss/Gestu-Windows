//! One inference can select a label. The ordinary Windows or browser driver
//! resolves it against the live UI, performs approval and delivers the action.
use crate::stream::ToolSchema;
use gestu_storage::models::ToolCallRecord;
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Window,
    Page { open: Option<String> },
    BriefVoice,
}

#[derive(Debug, Clone)]
pub struct DirectTurn {
    pub route: Route,
    pub acknowledgement: String,
}

impl DirectTurn {
    pub fn reduce(&self, schemas: &mut Vec<ToolSchema>) -> bool {
        let available = |name: &str| schemas.iter().any(|s| s.name == name);
        let (tool, description, parameters) = match &self.route {
            Route::BriefVoice => {
                schemas.clear();
                return true;
            }
            Route::Window => {
                if !available("desktop_ui_tree")
                    || !schemas.iter().any(|s| {
                        s.name == "desktop_click"
                            && s.parameters["properties"]["target"].is_object()
                    })
                {
                    return false;
                }
                (
                    "desktop_click",
                    "Inspects the window UI tree and clicks the unique control at its actual screen coordinates. Use only the literal label or identifying word or number, without instructions or field names.",
                    json!({"type":"object","properties":{"window_title":{"type":"string"},"target":{"type":"string"}},"required":["window_title","target"],"additionalProperties":false}),
                )
            }
            Route::Page { open } => {
                if !available("browser_click")
                    || !available("browser_snapshot")
                    || open.is_some() && !available("browser_navigate")
                {
                    return false;
                }
                (
                    "browser_click",
                    if open.is_some() {
                        "Opens the requested URL, inspects the page and clicks a unique visible label. Supply only its identifying word, number or literal label."
                    } else {
                        "Inspects the current page and clicks a unique visible label. Supply only its identifying word, number or literal label."
                    },
                    json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"],"additionalProperties":false}),
                )
            }
        };
        *schemas = vec![ToolSchema {
            name: tool.into(),
            description: description.into(),
            parameters,
        }];
        true
    }

    // Keep the pinned persona, user preferences, workspace instructions and safety rules.
    // Omit Gestu's static widget manuals and unrelated tool guidance on this request only.
    pub fn prompt(&self, original: &str) -> String {
        use crate::{prompt::*, prompt_ui::*};
        let mut prompt = original.to_owned();
        for v in [true, false] {
            for section in [
                dynamic_ui_catalog_section(v),
                dynamic_ui_rules_section(v),
                compact_local_ui_section(v),
            ] {
                prompt = prompt.replace(section.trim(), "");
            }
        }
        for section in [live_widget_section(), vector_art_section()] {
            prompt = prompt.replace(section.trim(), "");
        }
        for section in [
            DEFAULT_TOOL_USE_SECTION,
            LOCAL_TOOL_USE_SECTION,
            DEFAULT_AUTOMATION_SECTION,
        ] {
            prompt = prompt.replace(section.trim(), "");
        }
        prompt.push_str(match self.route{
            Route::BriefVoice=>"\nGive a brief spoken answer directly. Honor the requested format.",
            _=>"\nFor this single click request, call the supplied tool once with the identifying label from the user. It performs inspection, resolves coordinates and replies on success. No preliminary commentary. Ask if unclear.",
        });
        prompt
    }

    /// Only expand a single well-formed label call. An explicitly requested URL is
    /// copied from the user, never inferred. Each operation has its own approval.
    pub fn prepare(&self, calls: &mut Vec<ToolCallRecord>) -> bool {
        let [call] = calls.as_mut_slice() else {
            return false;
        };
        let Ok(mut args) = serde_json::from_str::<Value>(&call.arguments) else {
            return false;
        };
        let present = |k: &str| args[k].as_str().is_some_and(|s| !s.trim().is_empty());
        let Some(fields) = args.as_object() else {
            return false;
        };
        match &self.route {
            Route::Window
                if call.name == "desktop_click"
                    && present("target")
                    && present("window_title")
                    && fields
                        .keys()
                        .all(|k| matches!(k.as_str(), "target" | "window_title" | "finish")) => {}
            Route::Page { .. }
                if call.name == "browser_click"
                    && present("text")
                    && fields
                        .keys()
                        .all(|k| matches!(k.as_str(), "text" | "finish")) =>
            {
                args["unique_text"] = json!(true);
            }
            _ => return false,
        }
        args["finish"] = json!(true);
        call.arguments = args.to_string();
        if let Route::Page { open: Some(url) } = &self.route {
            calls.insert(
                0,
                ToolCallRecord {
                    id: format!("nav_{}", uuid::Uuid::new_v4().simple()),
                    name: "browser_navigate".into(),
                    arguments: json!({"url":url}).to_string(),
                    thought_signature: None,
                    responses_reasoning_items: None,
                },
            );
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn plan(route: Route) -> DirectTurn {
        DirectTurn {
            route,
            acknowledgement: "Done.".into(),
        }
    }
    fn call(name: &str, args: Value) -> ToolCallRecord {
        ToolCallRecord {
            id: "c".into(),
            name: name.into(),
            arguments: args.to_string(),
            thought_signature: None,
            responses_reasoning_items: None,
        }
    }
    #[test]
    fn requires_enabled_tools_and_never_invents_a_destination() {
        let p = plan(Route::Page {
            open: Some("https://example.org".into()),
        });
        let mut tools = vec![];
        for name in ["browser_click", "browser_snapshot", "browser_navigate"] {
            assert!(!p.reduce(&mut tools));
            tools.push(ToolSchema {
                name: name.into(),
                description: String::new(),
                parameters: json!({}),
            });
        }
        assert!(p.reduce(&mut tools));
        assert_eq!(tools.len(), 1);
        let mut c = vec![call("browser_click", json!({"text":"Review"}))];
        assert!(p.prepare(&mut c));
        assert_eq!(c[0].name, "browser_navigate");
        assert_eq!(c[0].arguments, r#"{"url":"https://example.org"}"#);
        assert!(c[1].arguments.contains("unique_text"));
        assert!(!p.prepare(&mut c));
    }
    #[test]
    fn no_shortcut_for_coordinates_or_verification() {
        let p = plan(Route::Window);
        for value in [
            json!({"x":1,"y":2}),
            json!({"target":"Apply"}),
            json!({"target":"OK","window_title":"Editor","expect_text":"saved"}),
        ] {
            assert!(!p.prepare(&mut vec![call("desktop_click", value)]));
        }
        let mut c = vec![call(
            "desktop_click",
            json!({"target":"Save","window_title":"Editor"}),
        )];
        assert!(p.prepare(&mut c));
        assert_eq!(
            serde_json::from_str::<Value>(&c[0].arguments).unwrap()["finish"],
            true
        );
    }
    #[test]
    fn keep_custom_rules() {
        let p = plan(Route::Window);
        let manual = crate::prompt_ui::live_widget_section();
        let prompt = p.prompt(&format!(
            "Always ask before submitting.\n{manual}\nPersonal notes"
        ));
        assert!(
            prompt.contains("Always ask before submitting.") && prompt.contains("Personal notes")
        );
        assert!(!prompt.contains(manual.trim()));
    }
}
