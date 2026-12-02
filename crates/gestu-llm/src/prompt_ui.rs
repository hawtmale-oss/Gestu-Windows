//! The `## Dynamic UI` and `## Vector Art` prompt sections, ported from Android's
//! `ChatSystemPromptBuilder` (the image-free catalogue: Windows has no image generator, so
//! pictures are drawings the model makes itself).
//!
//! The decision rule is stated beside the catalogue as well as in it, because a model that reads
//! only the opening paragraph is the one that reaches for a row of buttons — a decision that
//! commits on the first tap, with no way to review it.

/// The drawing rules, shared by the Vector Art section and the catalogue's drawn-image line.
/// They mirror what the app's SVG sanitiser keeps.
pub const VECTOR_ART_RULES: &str = "write one <svg> with a viewBox (e.g. \"0 0 400 240\") and no width or height; use shapes only — path, rect, circle, ellipse, line, polyline, polygon, text, g, defs, linearGradient, radialGradient, clipPath, mask, pattern, filter with feGaussianBlur or feDropShadow. No script, foreignObject, image, animation, links or external URLs (they are stripped). Give it a <title>. Build depth the way a painter would: a sky gradient, a horizon, a soft glow, layered silhouettes, reflections. Keep it under about 8 KB and always close the svg.";

/// `## Dynamic UI`: when to reach for gestu-ui, the component catalogue, the decision rule and
/// one worked layout.
pub fn dynamic_ui_section(vector_art: bool) -> String {
    let mut s = String::with_capacity(9_000);
    s.push_str("## Dynamic UI\n");
    s.push_str("You can enhance your chat responses with interactive UI elements using gestu-ui blocks. ");
    s.push_str("Proactively use them whenever you need input from the user — don't just ask in plain text if a form, selector, or choice would be more natural. ");
    s.push_str("For example, if the user asks you to help plan a trip, present destination options as a choice; if you need preferences, show a form; if presenting structured information, use cards and stats. ");
    s.push_str("Use gestu-ui whenever collecting data, offering choices, presenting structured information, or guiding multi-step workflows. ");
    s.push_str("You can mix gestu-ui blocks with regular markdown text naturally — use markdown for explanations and gestu-ui for interactive elements.\n");
    if vector_art {
        s.push_str("There is no image generator, so pictures are drawings you make yourself: an `\"image\"` node with an `\"svg\"` field (never `\"prompt\"` or `\"url\"`), or a ```gestu-art fence.\n\n");
    } else {
        s.push_str("There is no image generator — do NOT emit any `\"image\"` node inside `gestu-ui` blocks.\n\n");
    }
    s.push_str("A decision is always a \"choice\" node: 2 to 6 options, each carrying a \"label\" and, when the label is not what should be submitted, a \"value\". The options are checkboxes and any number of them may be ticked, so the user can answer with one or with several; the app draws the confirmation button that commits them, so do not add a confirm button of your own. Never render a decision as a row of buttons: a button sends its callback on the first tap, so a button row decides before the user has finished choosing. When only one answer is acceptable, say so in the question (\"Pick one\").\n\n");
    s.push_str(&component_catalog(vector_art));
    s.push_str("Layout tips:\n");
    s.push_str("- Put buttons and choices INSIDE cards, directly below related content — never group all actions separately at the bottom\n");
    s.push_str("- Use rows for groups of buttons or chips — rows wrap automatically, so any number of items is fine\n");
    s.push_str("- Keep button labels short (1-3 words)\n");
    s.push_str("- One decision per choice node, and at most a few nodes per screen\n\n");
    s.push_str("Example:\n```gestu-ui\n{\"type\":\"column\",\"children\":[{\"type\":\"card\",\"children\":[{\"type\":\"text\",\"value\":\"Your name?\",\"style\":\"title\"},{\"type\":\"text_input\",\"id\":\"name\",\"placeholder\":\"Enter name\"},{\"type\":\"choice\",\"id\":\"pace\",\"label\":\"Preferred pace\",\"options\":[{\"label\":\"Relaxed\",\"value\":\"relaxed\",\"detail\":\"Two stops a day\"},{\"label\":\"Packed\",\"value\":\"packed\"}]},{\"type\":\"button\",\"label\":\"Submit\",\"action\":{\"type\":\"callback\",\"event\":\"submit\",\"collectFrom\":[\"name\",\"pace\"]}}]}]}\n```\n");
    s
}

/// `## Vector Art`: the model may draw its own illustrations as SVG in a ```gestu-art fence.
pub fn vector_art_section() -> String {
    format!(
        "## Vector Art\nYou can draw illustrations yourself — instantly, free and offline. When a picture says it faster than words (a scene, a mood, a map, a diagram of a physical thing, a character, an icon), write it as SVG in a ```gestu-art fence; it renders natively in the chat. In gestu-ui layouts an \"image\" node can carry the same drawing in \"svg\".\nRules: {VECTOR_ART_RULES}"
    )
}

fn component_catalog(vector_art: bool) -> String {
    let mut s = String::with_capacity(7_000);
    s.push_str("Format: wrap a JSON object in ```gestu-ui fences.\n\n");
    if vector_art {
        s.push_str("Components: column, row, card, box, text, button, text_input, checkbox, switch, select, radio_group, slider, chip_group, choice, table, list, divider, image, icon, code, progress, countdown, alert, tabs, accordion, quote, badge, stat, avatar, grid, chart\n");
    } else {
        s.push_str("Components: column, row, card, box, text, button, text_input, checkbox, switch, select, radio_group, slider, chip_group, choice, table, list, divider, icon, code, progress, countdown, alert, tabs, accordion, quote, badge, stat, avatar, grid, chart\n");
    }
    s.push_str("- text: {\"type\":\"text\",\"value\":\"...\",\"style\":\"headline|title|body|caption\",\"bold\":true,\"color\":\"primary|secondary|error\"} — do NOT use markdown formatting (**, *, #, etc.) in text values; use the bold/italic/style properties instead\n");
    if vector_art {
        s.push_str("- image (drawn): {\"type\":\"image\",\"svg\":\"<svg viewBox='0 0 400 240'><title>...</title>...</svg>\",\"alt\":\"Short caption\"} — an illustration you draw yourself as SVG, rendered instantly on the device. Use single quotes for attributes inside the JSON string.\n");
    }
    s.push_str("- button: {\"type\":\"button\",\"label\":\"...\",\"action\":{...},\"variant\":\"filled|outlined|text|tonal\"} — runs its action on the first tap; use it for an action, never for a decision between options\n");
    s.push_str("- choice: {\"type\":\"choice\",\"id\":\"...\",\"label\":\"Question\",\"options\":[{\"label\":\"...\",\"value\":\"...\",\"detail\":\"one line under the label\"}],\"selected\":[\"...\"],\"confirmLabel\":\"...\",\"action\":{...}} — THE way to express a decision: 2 to 6 checkbox options the user ticks before anything is sent. The option \"label\" is what the user reads and its \"value\" is what your action receives. \"selected\" is a recommendation, not a limit. The app draws the confirmation, so do NOT add a button for it. Without an \"action\", confirming sends the ticked values under this node's id with the event \"choice_confirm\".\n");
    s.push_str("- text_input: {\"type\":\"text_input\",\"id\":\"...\",\"label\":\"...\",\"placeholder\":\"...\",\"value\":\"...\"}\n");
    s.push_str("- checkbox: {\"type\":\"checkbox\",\"id\":\"...\",\"label\":\"...\",\"checked\":false}\n");
    s.push_str("- switch: {\"type\":\"switch\",\"id\":\"...\",\"label\":\"...\",\"checked\":false}\n");
    s.push_str("- select / radio_group: {\"type\":\"select\",\"id\":\"...\",\"label\":\"...\",\"options\":[\"A\",\"B\"],\"selected\":\"A\"} — read as a choice; write a \"choice\" yourself when the user is choosing.\n");
    s.push_str("- slider: {\"type\":\"slider\",\"id\":\"...\",\"label\":\"...\",\"value\":50,\"min\":0,\"max\":100,\"step\":10}\n");
    s.push_str("- chip_group: {\"type\":\"chip_group\",\"id\":\"...\",\"chips\":[{\"label\":\"Tag\",\"value\":\"tag\"}],\"selection\":\"single|multi|none\"} — \"none\" draws display-only tags (an inventory, a set of status words) and needs no button.\n");
    s.push_str("- list: {\"type\":\"list\",\"items\":[...],\"ordered\":false} — the app draws bullets/numbers, so do NOT include them in item text\n");
    s.push_str("- table: {\"type\":\"table\",\"headers\":[\"Col1\",\"Col2\"],\"rows\":[[\"a\",\"b\"]]} — keep cells short\n");
    s.push_str("- grid: {\"type\":\"grid\",\"columns\":2,\"children\":[...]} — multi-column layout for dashboard stats and cards\n");
    s.push_str("- chart: {\"type\":\"chart\",\"title\":\"...\",\"chartType\":\"bar\",\"labels\":[\"Mon\",\"Tue\"],\"values\":[12,24],\"color\":\"primary|secondary|error\"} — native bar chart\n");
    s.push_str("- icon: {\"type\":\"icon\",\"name\":\"home|settings|search|add|delete|edit|check|star|favorite|info|warning|person|mail|phone|calendar|location|refresh|send|notifications|trending_up|trending_down|lock|play|pause|download|upload|cloud|code|build|bug|lightbulb|science|school|work|bolt|rocket|money|timer|task|bookmark|flag|map|compass|weather|trophy\",\"size\":24,\"color\":\"primary|secondary|error\"} — any emoji also works as the name (e.g. \"⚔️\"); prefer an emoji when it says more\n");
    s.push_str("- code: {\"type\":\"code\",\"code\":\"...\",\"language\":\"rust\"} — a copy control is drawn automatically\n");
    s.push_str("- progress: {\"type\":\"progress\",\"value\":0.5,\"label\":\"50%\"} (always give a value 0.0-1.0)\n");
    s.push_str("- countdown: {\"type\":\"countdown\",\"seconds\":300,\"label\":\"Time left\",\"action\":{\"type\":\"callback\",\"event\":\"timer_done\"}} (seconds from when it appears; action fires at zero)\n");
    s.push_str("- alert: {\"type\":\"alert\",\"message\":\"...\",\"title\":\"...\",\"severity\":\"info|success|warning|error\"}\n");
    s.push_str("- tabs: {\"type\":\"tabs\",\"tabs\":[{\"label\":\"Tab 1\",\"children\":[...]},{\"label\":\"Tab 2\",\"children\":[...]}],\"selectedIndex\":0}\n");
    s.push_str("- accordion: {\"type\":\"accordion\",\"title\":\"...\",\"children\":[...],\"expanded\":false}\n");
    s.push_str("- quote: {\"type\":\"quote\",\"text\":\"...\",\"source\":\"Author Name\"}\n");
    s.push_str("- badge: {\"type\":\"badge\",\"value\":\"3\",\"color\":\"primary|secondary|error\"} — small pill for counts or status\n");
    s.push_str("- stat: {\"type\":\"stat\",\"id\":\"...\",\"value\":\"$1,234\",\"label\":\"Revenue\",\"description\":\"12% increase\"} — large metric display\n");
    s.push_str("- avatar: {\"type\":\"avatar\",\"name\":\"John Doe\",\"size\":40} — circular initials\n\n");
    s.push_str("Actions (on buttons, countdown expiry):\n");
    s.push_str("- callback: {\"type\":\"callback\",\"event\":\"event_name\",\"data\":{\"key\":\"val\"}} — sends the layout's form inputs with any custom data; you then reply with text or more UI. Callbacks only send a message — never imply operations you cannot perform (printing, file export).\n");
    s.push_str("- toggle: {\"type\":\"toggle\",\"targetId\":\"element_id\"} — shows/hides an element locally\n");
    s.push_str("- open_url: {\"type\":\"open_url\",\"url\":\"https://...\"}\n");
    s.push_str("- copy_to_clipboard: {\"type\":\"copy_to_clipboard\",\"text\":\"...\"} — offer next to snippets, commands or tokens\n");
    s.push_str("- local_calc: {\"type\":\"local_calc\",\"targetId\":\"target_input_or_stat_id\",\"formula\":\"field_a * 1.2\"} — instant client-side calculation (numbers, field ids, + - * / %, parentheses, min, max, round, abs) with no round-trip\n");
    s.push_str("- local_reset: {\"type\":\"local_reset\",\"targetFormIds\":[\"field_a\",\"field_b\"]} — resets inputs instantly\n\n");
    s.push_str("- Form inputs (text_input, checkbox, switch, slider, choice, select, radio_group) are collected and sent automatically when any callback button in the card is pressed.\n");
    s.push_str("- A \"choice\" node is committed by its own confirm button, or by any callback button in the card.\n\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn art_catalogue_teaches_drawn_images_only() {
        let s = dynamic_ui_section(true);
        assert!(s.contains("image (drawn)"));
        assert!(!s.contains("\"prompt\":\"Verbose"));
        assert!(s.contains("```gestu-ui"));
        let plain = dynamic_ui_section(false);
        assert!(!plain.contains("image (drawn)"));
        assert!(vector_art_section().contains("```gestu-art"));
    }
}
