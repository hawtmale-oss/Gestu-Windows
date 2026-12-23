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
pub const VECTOR_ART_RULES: &str = "One closed <svg viewBox=\"0 0 400 240\"> (no width/height) with a <title>, <= 8 KB. Allowed: path, rect, circle, ellipse, line, polyline, polygon, text, g, defs, linearGradient, radialGradient, clipPath, mask, pattern, filter (feGaussianBlur, feDropShadow). No script, foreignObject, image, animation, links, or external URLs. Layer gradients, silhouettes, and highlights for depth.";

/// The live-widget short form: the model describes sliders, computed numbers and a chart in a
/// little JSON and the app builds the widget. A small local model writes this in a fraction of
/// the time a full HTML page takes, and can hardly get it wrong.
pub const LOCAL_WIDGET_SPEC_GUIDE: &str = "- ```gestu-widget fence (never ```json): for calculators, charts, or what-ifs — no tools, Python or PowerShell needed. Keys: `inputs` ([{id,label,min,max,step,value}]), `outputs` ([{label,formula,prefix,format:compact|currency|percent}]), `chart` ({type:line|bar,x_to,series:[{label,y}]}), `ask` ([{label,prompt}]):\n```gestu-widget\n{\"title\":\"Savings\",\"inputs\":[{\"id\":\"rate\",\"label\":\"Rate %\",\"min\":0,\"max\":10,\"step\":0.5,\"value\":5},{\"id\":\"years\",\"label\":\"Years\",\"min\":1,\"max\":30,\"value\":10}],\"outputs\":[{\"label\":\"After {years} years\",\"formula\":\"1000*(1+rate/100)^years\",\"prefix\":\"$\",\"format\":\"compact\"}],\"chart\":{\"x_to\":\"years\",\"series\":[{\"label\":\"Balance\",\"y\":\"1000*(1+rate/100)^x\"}]}}\n```\n";

/// Compact UI prompt for `SystemPromptVariant::ChatLocal` (~1.6–1.9 KB).
/// Gives smaller on-device models everything needed to emit interactive `gestu-ui` cards
/// (plus brief `gestu-widget` / `gestu-art` pointers) without burning context or triggering
/// documentation tool-search loops.
pub fn compact_local_ui_section(vector_art: bool) -> String {
    let mut s = String::with_capacity(1_950);
    s.push_str("## Interactive UI & Widgets\n");
    s.push_str(UI_NO_TOOL_LOOKUP_RULE);
    s.push_str("\n\n");
    s.push_str("- ```gestu-ui fence: Always use ```gestu-ui (never ```json). When the user asks you to help choose/pick between options (e.g., hikes, restaurants, plans, activities), reply directly with a brief intro line followed by a `gestu-ui` choice card (2-6 `options` with `label`, `value`, `detail`; app draws Confirm — never add a submit button) instead of a plain markdown table or bullet list.\n");
    s.push_str("Components: card, text, heading, stat, grid, table, list, alert, text_input, slider, checkbox, switch, select, choice, button.\n");
    s.push_str("```gestu-ui\n{\"type\":\"column\",\"children\":[{\"type\":\"card\",\"children\":[{\"type\":\"text\",\"value\":\"Choose a hike\",\"style\":\"title\",\"bold\":true},{\"type\":\"choice\",\"id\":\"hike\",\"label\":\"Pick one\",\"options\":[{\"label\":\"Ridge Loop\",\"value\":\"ridge\",\"detail\":\"4 mi · Moderate\"},{\"label\":\"Creek Trail\",\"value\":\"creek\",\"detail\":\"2.5 mi · Easy\"},{\"label\":\"Summit Spur\",\"value\":\"summit\",\"detail\":\"7 mi · Hard\"}]}]}]}\n```\n");
    s.push_str(LOCAL_WIDGET_SPEC_GUIDE);
    if vector_art {
        s.push_str("- `gestu-art` (SVG): One `<svg viewBox=\"0 0 400 240\"><title>...</title>...</svg>`, shapes/gradients, <= 8 KB.\n");
    }
    s
}

/// `## Dynamic UI`: pure component/action schema reference, layout tips, and one worked layout.
/// Behavioral guardrails live in `dynamic_ui_rules_section` so they can be placed in high-attention
/// recency without burying NEVER/ALWAYS constraints inside the mid-prompt reference catalogue.
pub fn dynamic_ui_catalog_section(vector_art: bool) -> String {
    let mut s = String::with_capacity(4_100);
    s.push_str("## Dynamic UI\n");
    s.push_str("Use ```gestu-ui JSON fences for choices, forms, structured cards/stats, and multi-step flows alongside markdown.\n\n");
    s.push_str(&component_catalog(vector_art));
    s.push_str("Layout: place choices/buttons inside cards below related content; use auto-wrapping rows for button/chip groups; keep button labels 1–3 words; one decision per choice, a few nodes per screen.\n\n");
    s.push_str("Example:\n```gestu-ui\n{\"type\":\"column\",\"children\":[{\"type\":\"card\",\"title\":\"Trip setup\",\"children\":[{\"type\":\"text_input\",\"id\":\"name\",\"label\":\"Your name\",\"placeholder\":\"Enter name\"},{\"type\":\"choice\",\"id\":\"pace\",\"label\":\"Preferred pace (Pick one)\",\"options\":[{\"label\":\"Relaxed\",\"value\":\"relaxed\",\"detail\":\"Two stops a day\"},{\"label\":\"Packed\",\"value\":\"packed\"}],\"confirmLabel\":\"Continue\",\"action\":{\"type\":\"callback\",\"event\":\"trip_setup\",\"collectFrom\":[\"name\",\"pace\"]}}]}]}\n```\n");
    s
}

/// `## Dynamic UI Rules`: high-attention behavioral constraints for `gestu-ui` / `gestu-art`
/// (anti-lookup rule, `choice` decision rule, drawn-SVG-only image rule, and callback scope).
pub fn dynamic_ui_rules_section(vector_art: bool) -> String {
    let mut s = String::with_capacity(700);
    s.push_str("## Dynamic UI Rules\n");
    s.push_str(UI_NO_TOOL_LOOKUP_RULE);
    s.push('\n');
    s.push_str("Decision rule: ALWAYS use a `choice` node (2–6 checkbox options, app draws Confirm — never add a confirm button or use a button row, which fires on first tap). For single-pick, say \"Pick one\" in the label.\n");
    if vector_art {
        s.push_str("No image generator: draw pictures yourself via `\"image\"` (`\"svg\"` only, never `\"prompt\"`/`\"url\"`) or a ```gestu-art fence.\n");
    } else {
        s.push_str("No image generator — never emit `\"image\"` nodes.\n");
    }
    s.push_str("Callback buttons return form inputs + data to you — never imply unsupported actions like printing or export.\n");
    s
}

/// Combined `## Dynamic UI` section (catalogue + behavioral rules) for direct callers and tests.
pub fn dynamic_ui_section(vector_art: bool) -> String {
    let mut s = dynamic_ui_catalog_section(vector_art);
    s.push('\n');
    s.push_str(&dynamic_ui_rules_section(vector_art));
    s
}

/// `## Vector Art`: the model may draw its own illustrations as SVG in a ```gestu-art fence.
pub fn vector_art_section() -> String {
    format!(
        "## Vector Art\nDraw illustrations natively as SVG in ```gestu-art fences (or in gestu-ui `\"image\"` `\"svg\"`).\nRules: {VECTOR_ART_RULES}"
    )
}

/// `## Live Widgets`: single-file HTML mini-apps in a ```gestu-widget fence, run offline in a
/// sandboxed window with the Gestu runtime (ported from Android's `appendLiveWidgetSection`).
pub fn live_widget_section() -> String {
    let mut s = String::with_capacity(3_000);
    s.push_str("## Live Widgets\n");
    s.push_str("For interactive visuals, calculators, simulations, charts, or mini-games that should move or recalculate live without round-trips, emit one self-contained HTML doc in a ```gestu-widget fence (prefer gestu-ui for plain forms/choices; max 1 widget per reply with brief markdown around it).\n");
    s.push_str("Rules:\n");
    s.push_str("- Single file, offline: inline <style>/<script> only; no external URLs/CDNs, fetch/XHR/WS, storage, window.open, or workers. Use plain `<script>` — never `<script type=\"module\">` when using inline `onclick`/event handlers (module scope hides globals). Close every tag.\n");
    s.push_str("- Theme/base CSS provided for button, input, select, range, table, .card, .row, .grid, .stat (.v, .l), .pill, .muted. CSS vars: --g-gold, --g-frost, --g-sage, --g-coral, --g-violet, --g-ink, --g-ink-2, --g-ink-3, --g-surface, --g-surface-2, --g-line. No page background, outer border, outer margins, or `100vh`/`height:100%` on `html`/`body` (breaks auto-height); design for ~640px width.\n");
    s.push_str("Runtime API:\n");
    s.push_str("- `Gestu.theme` — hex colors for Canvas 2D & Chart JS (`gold`, `frost`, `sage`, `coral`, `violet`, `ink`, `ink2`, `ink3`, `surface`, `surface2`, `line`, `series`, `dark`); NEVER pass CSS `var(--g-*)` into Canvas `fillStyle`/`strokeStyle`.\n");
    s.push_str(
        "- `const s = Gestu.state({rate: 5}, s => { ... })` — reactive store (1 render/frame).\n",
    );
    s.push_str("- `<input type=\"range\" data-bind=\"rate\" ...>` (2-way bind); `<span data-text=\"rate\" data-format=\"1|compact\" data-prefix=\"$\" data-suffix=\"%\"></span>`.\n");
    s.push_str("- `new Chart(el, {type, data:{labels, datasets:[{label, data, fill, borderDash}]}, options:{plugins:{title:{text}}, scales:{y:{min, max}}}})` — Chart.js-compatible (line/bar/scatter/pie/doughnut); mutate `chart.data` + `chart.update()`.\n");
    s.push_str("- `Gestu.send(\"text\")` (from user button click), `Gestu.format(n, d)`, `Gestu.compact(n)`.\n");
    s.push_str("Example:\n```gestu-widget\n<title>Compound growth</title>\n<div class=\"grid\"><div class=\"stat\"><span class=\"v gold\" data-text=\"total\" data-format=\"compact\" data-prefix=\"$\"></span><span class=\"l\">After <span data-text=\"years\"></span> years</span></div></div>\n<label>Rate <span data-text=\"rate\" data-suffix=\"%\"></span></label><input type=\"range\" data-bind=\"rate\" min=\"0\" max=\"15\" step=\"0.5\">\n<label>Years</label><input type=\"range\" data-bind=\"years\" min=\"1\" max=\"40\">\n<canvas id=\"c\"></canvas>\n<button onclick=\"Gestu.send('Explain why the curve bends upward')\">Why does it curve?</button>\n<script>\nconst chart = new Chart(document.getElementById('c'), {type: 'line', data: {labels: [], datasets: [{label: 'Balance', data: [], fill: true}]}});\nconst s = Gestu.state({rate: 6, years: 20, total: 0}, s => {\nconst pts = Array.from({length: s.years + 1}, (_, y) => 10000 * Math.pow(1 + s.rate / 100, y));\nchart.data.labels = pts.map((_, y) => y);\nchart.data.datasets[0].data = pts;\nchart.update();\ns.total = Math.round(pts[pts.length - 1]);\n});\n</script>\n```\n");
    s
}

fn component_catalog(vector_art: bool) -> String {
    let mut s = String::with_capacity(3_400);
    s.push_str("Containers (wrap JSON in ```gestu-ui): column, row, card (optional `title`), box (`children:[...]`), divider.\n");
    s.push_str("- text: {\"type\":\"text\",\"value\":\"...\",\"style\":\"headline|title|body|caption\",\"bold\":true,\"color\":\"primary|secondary|error\"} (plain text, no markdown)\n");
    if vector_art {
        s.push_str("- image (drawn): {\"type\":\"image\",\"svg\":\"<svg viewBox='0 0 400 240'><title>...</title>...</svg>\",\"alt\":\"Caption\"} (single quotes in SVG attrs)\n");
    }
    s.push_str("- button: {\"type\":\"button\",\"label\":\"...\",\"action\":{...},\"variant\":\"filled|outlined|text|tonal\"} (actions only, not decisions)\n");
    s.push_str("- choice: {\"type\":\"choice\",\"id\":\"...\",\"label\":\"Question\",\"options\":[{\"label\":\"...\",\"value\":\"...\",\"detail\":\"...\"}],\"selected\":[\"...\"],\"confirmLabel\":\"...\",\"action\":{...}} (default event `choice_confirm`)\n");
    s.push_str("- text_input: {\"type\":\"text_input\",\"id\":\"...\",\"label\":\"...\",\"placeholder\":\"...\",\"value\":\"...\"}\n");
    s.push_str("- checkbox / switch: {\"type\":\"checkbox|switch\",\"id\":\"...\",\"label\":\"...\",\"checked\":false}\n");
    s.push_str("- select / radio_group: {\"type\":\"select\",\"id\":\"...\",\"label\":\"...\",\"options\":[\"A\",\"B\"],\"selected\":\"A\"} (prefer `choice`)\n");
    s.push_str("- slider: {\"type\":\"slider\",\"id\":\"...\",\"label\":\"...\",\"value\":50,\"min\":0,\"max\":100,\"step\":10}\n");
    s.push_str("- chip_group: {\"type\":\"chip_group\",\"id\":\"...\",\"chips\":[{\"label\":\"Tag\",\"value\":\"tag\"}],\"selection\":\"single|multi|none\"}\n");
    s.push_str(
        "- list: {\"type\":\"list\",\"items\":[...],\"ordered\":false} (no manual bullets)\n",
    );
    s.push_str("- table: {\"type\":\"table\",\"headers\":[...],\"rows\":[[...]]} (short cells)\n");
    s.push_str("- grid: {\"type\":\"grid\",\"columns\":2,\"children\":[...]}\n");
    s.push_str("- chart: {\"type\":\"chart\",\"title\":\"...\",\"chartType\":\"bar|line|pie\",\"labels\":[...],\"values\":[...],\"color\":\"primary|secondary|error\"}\n");
    s.push_str("- icon: {\"type\":\"icon\",\"name\":\"home|settings|search|check|star|info|warning|mail|calendar|code\",\"size\":24,\"color\":\"primary|secondary|error\"} (or emoji, e.g. \"⚔️\")\n");
    s.push_str("- code: {\"type\":\"code\",\"code\":\"...\",\"language\":\"rust\"} (auto copy)\n");
    s.push_str("- progress: {\"type\":\"progress\",\"value\":0.5,\"label\":\"50%\"} (0.0–1.0)\n");
    s.push_str("- countdown: {\"type\":\"countdown\",\"seconds\":300,\"label\":\"Time left\",\"action\":{...}}\n");
    s.push_str("- alert: {\"type\":\"alert\",\"message\":\"...\",\"title\":\"...\",\"severity\":\"info|success|warning|error\"}\n");
    s.push_str("- tabs: {\"type\":\"tabs\",\"tabs\":[{\"label\":\"Tab 1\",\"children\":[...]}],\"selectedIndex\":0}\n");
    s.push_str("- accordion: {\"type\":\"accordion\",\"title\":\"...\",\"children\":[...],\"expanded\":false}\n");
    s.push_str("- quote: {\"type\":\"quote\",\"text\":\"...\",\"source\":\"Author\"}\n");
    s.push_str(
        "- badge: {\"type\":\"badge\",\"value\":\"3\",\"color\":\"primary|secondary|error\"}\n",
    );
    s.push_str("- stat: {\"type\":\"stat\",\"id\":\"...\",\"value\":\"$1,234\",\"label\":\"Revenue\",\"description\":\"+12%\"}\n");
    s.push_str("- avatar: {\"type\":\"avatar\",\"name\":\"John Doe\",\"size\":40}\n\n");
    s.push_str("Actions (buttons, countdown):\n");
    s.push_str("- callback: {\"type\":\"callback\",\"event\":\"name\",\"data\":{...}} (returns form inputs + data)\n");
    s.push_str("- toggle: {\"type\":\"toggle\",\"targetId\":\"id\"} | open_url: {\"type\":\"open_url\",\"url\":\"https://...\"} | copy_to_clipboard: {\"type\":\"copy_to_clipboard\",\"text\":\"...\"}\n");
    s.push_str("- local_calc: {\"type\":\"local_calc\",\"targetId\":\"id\",\"formula\":\"a * 1.2\"} (client-side: numbers, field ids, + - * / %, (), min, max, round, abs)\n");
    s.push_str("- local_reset: {\"type\":\"local_reset\",\"targetFormIds\":[\"a\",\"b\"]}\n");
    s.push_str("Form inputs (text_input, checkbox, switch, slider, choice, select, radio_group) auto-collect on card callbacks (`choice` has its own Confirm).\n\n");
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
        assert!(section.contains(
            "reply directly with a brief intro line followed by a `gestu-ui` choice card"
        ));
        assert!(section.contains("instead of a plain markdown table or bullet list"));

        // Extract and validate the embedded 1-shot ```gestu-ui JSON example.
        let start =
            section.find("```gestu-ui\n").expect("gestu-ui fence start") + "```gestu-ui\n".len();
        let end = section[start..].find("\n```").expect("gestu-ui fence end") + start;
        let json_str = &section[start..end];
        let parsed: serde_json::Value =
            serde_json::from_str(json_str).expect("1-shot choice card example must be valid JSON");
        let choice = &parsed["children"][0]["children"][1];
        assert_eq!(choice["type"], "choice");
        assert_eq!(choice["options"].as_array().map(|a| a.len()), Some(3));

        // P2 #3: explicitly warn against ```json and provide compact component list.
        assert!(section.contains("Always use ```gestu-ui (never ```json)"));
        assert!(!section.contains("`gestu-ui` (JSON)"));
        assert!(!section.contains("`gestu-widget` (JSON)"));
        assert!(section.contains("never ```json"));
        for comp in [
            "card",
            "text",
            "heading",
            "stat",
            "grid",
            "table",
            "list",
            "alert",
            "text_input",
            "slider",
            "checkbox",
            "switch",
            "select",
            "choice",
            "button",
        ] {
            assert!(
                section.contains(comp),
                "compact_local_ui_section missing component '{comp}'"
            );
        }
    }

    #[test]
    fn dynamic_ui_example_has_no_redundant_submit_button_and_documents_card_title_and_chart_type() {
        let catalog = dynamic_ui_catalog_section(true);
        assert!(catalog.contains("card (optional `title`)"));
        assert!(catalog.contains("\"chartType\":\"bar|line|pie\""));
        assert!(catalog.contains("default event `choice_confirm`"));

        let start =
            catalog.find("Example:\n```gestu-ui\n").expect("example fence start")
                + "Example:\n```gestu-ui\n".len();
        let end = catalog[start..].find("\n```").expect("example fence end") + start;
        let parsed: serde_json::Value =
            serde_json::from_str(&catalog[start..end]).expect("worked example must be valid JSON");
        let card = &parsed["children"][0];
        assert_eq!(card["type"], "card");
        assert!(card["title"].as_str().is_some_and(|t| !t.is_empty()));
        let card_children = card["children"].as_array().expect("card children");
        let has_choice = card_children.iter().any(|c| c["type"] == "choice");
        let has_button = card_children.iter().any(|c| c["type"] == "button");
        assert!(has_choice, "worked example should demonstrate choice");
        assert!(
            !has_button,
            "worked example must not combine choice and a separate Submit button in the same card"
        );
        let choice = card_children
            .iter()
            .find(|c| c["type"] == "choice")
            .unwrap();
        assert_eq!(choice["action"]["type"], "callback");
    }

    #[test]
    fn live_widget_section_documents_gestu_theme_and_canvas_layout_script_pitfalls() {
        let s = live_widget_section();
        assert!(s.contains("Gestu.theme"));
        assert!(s.contains("fillStyle"));
        assert!(s.contains("var(--g-*)"));
        assert!(s.contains("100vh"));
        assert!(s.contains("height:100%"));
        assert!(s.contains("<script type=\"module\">"));
    }
}
