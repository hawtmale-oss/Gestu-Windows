//! The `## Dynamic UI` and `## Vector Art` prompt sections, ported from Android's
//! `ChatSystemPromptBuilder` (the image-free catalogue: Windows has no image generator, so
//! pictures are drawings the model makes itself).
//!
//! The decision rule is stated beside the catalogue as well as in it, because a model that reads
//! only the opening paragraph is the one that reaches for a row of buttons — a decision that
//! commits on the first tap, with no way to review it.

/// Explicit rule preventing models from calling file/web/memory/tool-search tools to look up
/// built-in response fence syntax.
pub const UI_NO_TOOL_LOOKUP_RULE: &str = "These UI formats (`gestu-ui`, `gestu-widget`, `gestu-art`) are built-in response fences defined right here. NEVER call file, web, memory, or tool-search tools to look up Gestu UI/card/widget documentation or schemas.";

/// The drawing rules, shared by the Vector Art section and the catalogue's drawn-image line.
/// They mirror what the app's SVG sanitiser keeps.
pub const VECTOR_ART_RULES: &str = "write one <svg> with a viewBox (e.g. \"0 0 400 240\") and no width or height; use shapes only — path, rect, circle, ellipse, line, polyline, polygon, text, g, defs, linearGradient, radialGradient, clipPath, mask, pattern, filter with feGaussianBlur or feDropShadow. No script, foreignObject, image, animation, links or external URLs (they are stripped). Give it a <title>. Build depth the way a painter would: a sky gradient, a horizon, a soft glow, layered silhouettes, reflections. Keep it under about 8 KB and always close the svg.";

/// The live-widget short form: the model describes sliders, computed numbers and a chart in a
/// little JSON and the app builds the widget. A small local model writes this in a fraction of
/// the time a full HTML page takes, and can hardly get it wrong.
pub const LOCAL_WIDGET_SPEC_GUIDE: &str = "- `gestu-widget` (JSON): for a calculator, chart or what-if, reply directly with JSON and the app builds sliders, numbers and a chart itself — no tools, Python or PowerShell needed. `inputs`: sliders {id,label,min,max,step,value}. `outputs`: {label (may show {id}), formula (ids, + - * / ^ ( ), min max round sqrt; a % slider holds 4 for 4%, so write rate/100), prefix, format: compact|currency|percent}. `chart`: {type line|bar, x_to: number or input id, series:[{label, y: formula of x}]}. `ask`: [{label, prompt}] follow-up buttons. Only JSON in the fence:\n```gestu-widget\n{\"title\":\"Savings\",\"inputs\":[{\"id\":\"rate\",\"label\":\"Rate %\",\"min\":0,\"max\":10,\"step\":0.5,\"value\":5},{\"id\":\"years\",\"label\":\"Years\",\"min\":1,\"max\":30,\"value\":10}],\"outputs\":[{\"label\":\"After {years} years\",\"formula\":\"1000*(1+rate/100)^years\",\"prefix\":\"$\",\"format\":\"compact\"}],\"chart\":{\"x_to\":\"years\",\"series\":[{\"label\":\"Balance\",\"y\":\"1000*(1+rate/100)^x\"}]}}\n```\n";

/// Compact UI prompt for `SystemPromptVariant::ChatLocal` (~1.0–1.2 KB).
/// Gives smaller on-device models everything needed to emit interactive `gestu-ui` choice cards
/// (plus brief `gestu-widget` / `gestu-art` pointers) without burning context or triggering
/// documentation tool-search loops.
pub fn compact_local_ui_section(vector_art: bool) -> String {
    let mut s = String::with_capacity(1_300);
    s.push_str("## Interactive UI & Widgets\n");
    s.push_str(UI_NO_TOOL_LOOKUP_RULE);
    s.push_str("\n\n");
    s.push_str("- `gestu-ui` (JSON): When the user asks you to help choose/pick between options (e.g., hikes, restaurants, plans, activities), reply directly with a brief intro line followed by a `gestu-ui` choice card (using the exact JSON structure below) instead of a plain markdown table or bullet list. Use 2-6 `options` (`label`, `value`, `detail`); the app draws Confirm, so never add a submit button.\n");
    s.push_str("```gestu-ui\n{\"type\":\"column\",\"children\":[{\"type\":\"card\",\"children\":[{\"type\":\"text\",\"value\":\"Choose a hike\",\"style\":\"title\",\"bold\":true},{\"type\":\"choice\",\"id\":\"hike\",\"label\":\"Pick one\",\"options\":[{\"label\":\"Ridge Loop\",\"value\":\"ridge\",\"detail\":\"4 mi · Moderate\"},{\"label\":\"Creek Trail\",\"value\":\"creek\",\"detail\":\"2.5 mi · Easy\"},{\"label\":\"Summit Spur\",\"value\":\"summit\",\"detail\":\"7 mi · Hard\"}]}]}]}\n```\n");
    s.push_str(LOCAL_WIDGET_SPEC_GUIDE);
    if vector_art {
        s.push_str("- `gestu-art` (SVG): One `<svg viewBox=\"0 0 400 240\"><title>...</title>...</svg>`, shapes/gradients, <= 8 KB.\n");
    }
    s
}

/// `## Dynamic UI`: when to reach for gestu-ui, the component catalogue, the decision rule and
/// one worked layout.
pub fn dynamic_ui_section(vector_art: bool) -> String {
    let mut s = String::with_capacity(9_200);
    s.push_str("## Dynamic UI\n");
    s.push_str(UI_NO_TOOL_LOOKUP_RULE);
    s.push('\n');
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

/// `## Live Widgets`: single-file HTML mini-apps in a ```gestu-widget fence, run offline in a
/// sandboxed window with the Gestu runtime (ported from Android's `appendLiveWidgetSection`).
pub fn live_widget_section() -> String {
    let mut s = String::with_capacity(4_000);
    s.push_str("## Live Widgets\n");
    s.push_str("When a visual or hands-on explanation beats prose — visualising data, exploring a formula, simulating a dynamic system (compound interest, a pendulum, a queue, an epidemic curve, a sorting algorithm), comparing scenarios, or a small calculator or game — build a live widget: one complete, self-contained HTML document in a ```gestu-widget fence. ");
    s.push_str("It runs on the user's PC in a sandboxed window, so moving a slider re-computes and re-draws instantly with no round-trip to you. Prefer gestu-ui for plain forms and choices; prefer a live widget when something should move, re-calculate or be explored. At most one widget per reply, with a sentence or two of markdown around it.\n");
    s.push_str("Rules:\n");
    s.push_str("- Single file: inline <style> and inline <script> only. No external scripts, stylesheets, fonts, images or CDNs (they are stripped). Use inline SVG, canvas, CSS or data: URIs.\n");
    s.push_str("- Offline: fetch, XMLHttpRequest, WebSocket, cookies, localStorage, window.open and workers are disabled. Put all data in the script.\n");
    s.push_str("- The app supplies a dark/light theme, fonts and base styles for button, input, select, range sliders, table, .card, .row, .grid, .stat (.v value, .l label), .pill, .muted. CSS variables: --g-gold, --g-frost, --g-sage, --g-coral, --g-violet, --g-ink, --g-ink-2, --g-ink-3, --g-surface, --g-surface-2, --g-line. Do not set a page background, do not wrap the whole widget in a bordered container, and do not add outer margins. Design for a window about 640px wide; use .card only for a distinct group inside the widget.\n");
    s.push_str("- Close every tag and finish the script; the widget runs only once the fence is closed.\n");
    s.push_str("Runtime API (already loaded, use it):\n");
    s.push_str("- `const s = Gestu.state({rate: 5, years: 10}, s => { /* recompute + redraw */ })` — reactive store; assigning `s.rate = 7` re-runs the render once per frame.\n");
    s.push_str("- `<input type=\"range\" data-bind=\"rate\" min=\"0\" max=\"15\" step=\"0.5\">` binds an input to the store both ways; `<span data-text=\"rate\" data-format=\"1\" data-suffix=\"%\"></span>` displays a value (data-format = decimals or \"compact\").\n");
    s.push_str("- `new Chart(canvasEl, {type, data: {labels, datasets: [{label, data, fill, borderDash}]}, options: {plugins: {title: {text}}, scales: {y: {min, max}}}})` — Chart.js-compatible; types line, bar, scatter (data as {x, y}), pie, doughnut. Mutate `chart.data` then call `chart.update()`. Series colours follow the theme automatically.\n");
    s.push_str("- `Gestu.send(\"text\")` sends a follow-up question to you as the user (only from a button the user taps). `Gestu.format(n, digits)` and `Gestu.compact(n)` format numbers.\n");
    s.push_str("Example:\n```gestu-widget\n<title>Compound growth</title>\n<div class=\"grid\"><div class=\"stat\"><span class=\"v gold\" data-text=\"total\" data-format=\"compact\" data-prefix=\"$\"></span><span class=\"l\">After <span data-text=\"years\"></span> years</span></div></div>\n<label>Rate <span data-text=\"rate\" data-suffix=\"%\"></span></label><input type=\"range\" data-bind=\"rate\" min=\"0\" max=\"15\" step=\"0.5\">\n<label>Years</label><input type=\"range\" data-bind=\"years\" min=\"1\" max=\"40\">\n<canvas id=\"c\"></canvas>\n<button onclick=\"Gestu.send('Explain why the curve bends upward')\">Why does it curve?</button>\n<script>\nconst chart = new Chart(document.getElementById('c'), {type: 'line', data: {labels: [], datasets: [{label: 'Balance', data: [], fill: true}]}});\nconst s = Gestu.state({rate: 6, years: 20, total: 0}, s => {\nconst pts = Array.from({length: s.years + 1}, (_, y) => 10000 * Math.pow(1 + s.rate / 100, y));\nchart.data.labels = pts.map((_, y) => y);\nchart.data.datasets[0].data = pts;\nchart.update();\ns.total = Math.round(pts[pts.length - 1]);\n});\n</script>\n```\n");
    s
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

    #[test]
    fn compact_local_ui_has_clear_choice_card_trigger_and_valid_one_shot_json() {
        let section = compact_local_ui_section(true);
        assert!(
            section.len() >= 850 && section.len() <= 2_100,
            "compact_local_ui_section should remain ~1.0-2.1 KB (choice card + widget short form), got {} bytes",
            section.len()
        );
        assert!(section.contains("help choose/pick between options"));
        assert!(section.contains("reply directly with a brief intro line followed by a `gestu-ui` choice card"));
        assert!(section.contains("instead of a plain markdown table or bullet list"));

        // Extract and validate the embedded 1-shot ```gestu-ui JSON example.
        let start = section
            .find("```gestu-ui\n")
            .expect("gestu-ui fence start")
            + "```gestu-ui\n".len();
        let end = section[start..]
            .find("\n```")
            .expect("gestu-ui fence end")
            + start;
        let json_str = &section[start..end];
        let parsed: serde_json::Value =
            serde_json::from_str(json_str).expect("1-shot choice card example must be valid JSON");
        let choice = &parsed["children"][0]["children"][1];
        assert_eq!(choice["type"], "choice");
        assert_eq!(choice["options"].as_array().map(|a| a.len()), Some(3));
    }
}
