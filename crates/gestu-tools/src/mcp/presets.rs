use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use gestu_storage::models::{McpServerConfig, McpTransportType};
use serde_json::Value;

use crate::mcp::models::McpServerDraft;

#[derive(Debug, Clone)]
pub struct PopularMcpServer {
    pub name: &'static str,
    pub url: &'static str,
    pub description: &'static str,
    pub requires_auth: bool,
}

/// All 13 curated presets from `PopularMcpServers.kt`.
pub fn popular_mcp_servers() -> Vec<PopularMcpServer> {
    vec![
        PopularMcpServer {
            name: "Context7",
            url: "https://mcp.context7.com/mcp",
            description: "Up-to-date library and framework docs",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "MDN",
            url: "https://mcp.mdn.mozilla.net",
            description: "Web docs, search, and browser compatibility",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "DeepWiki",
            url: "https://mcp.deepwiki.com/mcp",
            description: "AI-powered docs for any GitHub repo",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "Parallel Search",
            url: "https://search.parallel.ai/mcp",
            description: "Realtime web search and content extraction",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "Yahoo Finance",
            url: "https://gateway.mcpservers.org/yahoo-finance/mcp",
            description: "Stock data, market news, and price history",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "CoinGecko",
            url: "https://mcp.api.coingecko.com/mcp",
            description: "Real-time crypto prices and market data",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "Jina AI",
            url: "https://mcp.jina.ai/v1",
            description: "Convert URLs to markdown, web search, image search",
            requires_auth: true,
        },
        PopularMcpServer {
            name: "Open-Meteo Weather",
            url: "https://mcp.open-mcp.org/api/server/open-weather@latest/mcp",
            description: "Global weather forecasts and air quality",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "Kiwi.com",
            url: "https://mcp.kiwi.com",
            description: "Flexible flight search across airlines",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "Malwarebytes",
            url: "https://scamguard.malwarebytes.com/claude/mcp",
            description: "Check links, phones, and emails for scams",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "tldraw",
            url: "https://tldraw-mcp-app.tldraw.workers.dev/mcp",
            description: "Diagrams and whiteboards",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "Find-A-Domain",
            url: "https://api.findadomain.dev/mcp",
            description: "Domain availability across 1,444+ TLDs",
            requires_auth: false,
        },
        PopularMcpServer {
            name: "SubwayInfo NYC",
            url: "https://subwayinfo.nyc/mcp",
            description: "Real-time NYC transit info",
            requires_auth: false,
        },
    ]
}

impl PopularMcpServer {
    pub fn to_config(&self, api_key: Option<&str>) -> McpServerConfig {
        let mut headers = BTreeMap::new();
        if let Some(k) = api_key
            && !k.trim().is_empty()
        {
            let trimmed = k.trim();
            let val = if trimmed.to_ascii_lowercase().starts_with("bearer ") {
                trimmed.to_string()
            } else {
                format!("Bearer {trimmed}")
            };
            headers.insert("Authorization".to_string(), val);
        }
        McpServerConfig {
            id: uuid::Uuid::new_v4().to_string(),
            name: self.name.to_string(),
            url: self.url.to_string(),
            headers,
            is_enabled: true,
            require_write_confirmation: true,
            transport_type: McpTransportType::Http,
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: String::new(),
            oauth: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClaudeImportResult {
    pub servers: Vec<McpServerConfig>,
    pub notes: Vec<String>,
}

/// Discovers MCP servers from `%APPDATA%\Claude\claude_desktop_config.json` (and MSIX Store packages if present).
pub fn import_claude_desktop_config(
    custom_claude_dirs: Option<Vec<PathBuf>>,
) -> ClaudeImportResult {
    let dirs = custom_claude_dirs.unwrap_or_else(default_claude_directories);
    if dirs.is_empty() {
        return ClaudeImportResult {
            servers: Vec::new(),
            notes: vec!["Claude Desktop data folder not found.".to_string()],
        };
    }

    let mut result = ClaudeImportResult::default();
    let mut seen_names = HashSet::new();

    for dir in dirs {
        let cfg_path = dir.join("claude_desktop_config.json");
        if !cfg_path.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&cfg_path) else {
            result
                .notes
                .push(format!("Could not read {}", cfg_path.display()));
            continue;
        };
        let drafts = parse_claude_config_json(&raw, &cfg_path, &mut result.notes);
        for d in drafts {
            if seen_names.insert(d.name.clone()) {
                result.servers.push(McpServerConfig {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: d.name,
                    url: d.url,
                    headers: d.headers,
                    is_enabled: true,
                    require_write_confirmation: true,
                    transport_type: d.transport,
                    command: d.command,
                    args: d.args,
                    env: d.env,
                    cwd: String::new(),
                    oauth: None,
                });
            }
        }
    }
    result
}

fn default_claude_directories() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata).join("Claude");
        if p.is_dir() {
            dirs.push(p);
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let pkg_root = PathBuf::from(local).join("Packages");
        if let Ok(entries) = std::fs::read_dir(pkg_root) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                if name.starts_with("claude") || name.starts_with("anthropicpbc") {
                    let candidate = e.path().join("LocalCache").join("Roaming").join("Claude");
                    if candidate.is_dir() {
                        dirs.push(candidate);
                    }
                }
            }
        }
    }
    dirs
}

pub fn parse_claude_config_json(
    raw: &str,
    path: &Path,
    notes: &mut Vec<String>,
) -> Vec<McpServerDraft> {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        notes.push(format!("Invalid JSON in {}", path.display()));
        return Vec::new();
    };
    let Some(servers) = val.get("mcpServers").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut drafts = Vec::new();
    for (name, spec) in servers {
        let Some(obj) = spec.as_object() else {
            continue;
        };
        if let Some(url) = obj.get("url").and_then(|v| v.as_str()) {
            let mut headers = BTreeMap::new();
            if let Some(hmap) = obj.get("headers").and_then(|v| v.as_object()) {
                for (hk, hv) in hmap {
                    if let Some(s) = hv.as_str() {
                        headers.insert(hk.clone(), s.to_string());
                    }
                }
            }
            drafts.push(McpServerDraft {
                name: name.clone(),
                url: url.to_string(),
                transport: McpTransportType::Http,
                command: String::new(),
                args: Vec::new(),
                env: BTreeMap::new(),
                headers,
            });
        } else if let Some(cmd) = obj.get("command").and_then(|v| v.as_str()) {
            let args = obj
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let mut env = BTreeMap::new();
            if let Some(emap) = obj.get("env").and_then(|v| v.as_object()) {
                for (ek, ev) in emap {
                    if let Some(s) = ev.as_str() {
                        env.insert(ek.clone(), s.to_string());
                    }
                }
            }
            drafts.push(McpServerDraft {
                name: name.clone(),
                url: String::new(),
                transport: McpTransportType::Stdio,
                command: cmd.to_string(),
                args,
                env,
                headers: BTreeMap::new(),
            });
        }
    }
    drafts
}
