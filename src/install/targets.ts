import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

/**
 * MCP configuration files of the supported agents, from their current documentation:
 *   claude-code  https://code.claude.com/docs/en/mcp                       .mcp.json, ~/.claude.json (mcpServers)
 *   cursor       https://cursor.com/docs/context/mcp                        .cursor/mcp.json, ~/.cursor/mcp.json (mcpServers)
 *   gemini       https://github.com/google-gemini/gemini-cli/blob/main/docs/tools/mcp-server.md
 *                                                                           .gemini/settings.json, ~/.gemini/settings.json (mcpServers)
 *   codex        https://developers.openai.com/codex/mcp, https://developers.openai.com/codex/config-advanced
 *                                                                           .codex/config.toml, $CODEX_HOME/config.toml (default ~/.codex) ([mcp_servers.skim])
 *   copilot      https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers,
 *                https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference
 *                                                                           .mcp.json, $COPILOT_HOME/mcp-config.json (default ~/.copilot) (mcpServers)
 *   devin        https://docs.devin.ai/desktop/devin-local/customizations, https://docs.devin.ai/cli/extensibility/mcp/configuration
 *                                                                           .devin/mcp_config.json, ~/.config/devin/mcp_config.json (mcpServers)
 *   opencode     https://opencode.ai/docs/mcp-servers/, https://opencode.ai/docs/config/
 *                                                                           opencode.json(c), ~/.config/opencode/opencode.json(c) (mcp.servers)
 */
export const TARGETS = ["claude-code", "cursor", "gemini", "codex", "copilot", "devin", "opencode"] as const;
export type Target = (typeof TARGETS)[number];
export type Scope = "project" | "global";

export interface ConfigLocation {
  target: Target;
  scope: Scope;
  /** Absolute path of the configuration file. */
  file: string;
  format: "json" | "toml";
  /** Key path of skim's entry: JSON members, or the TOML table name as one element. */
  key: readonly string[];
  /** The server entry for a command line [command, ...args]. */
  entry(command: readonly string[]): unknown;
}

/** Directories whose existence shows that an agent is used (project or global). */
export function markerDirs(target: Target, root: string): string[] {
  const home = homeDir();
  switch (target) {
    case "claude-code":
      return [join(root, ".claude"), join(home, ".claude")];
    case "cursor":
      return [join(root, ".cursor"), join(home, ".cursor")];
    case "gemini":
      return [join(root, ".gemini"), join(home, ".gemini")];
    case "codex":
      return [join(root, ".codex"), codexHome()];
    case "copilot":
      return [copilotHome()];
    case "devin":
      return [join(root, ".devin"), join(home, ".config", "devin")];
    case "opencode":
      return [join(root, ".opencode"), join(home, ".config", "opencode")];
  }
}

function homeDir(): string {
  return process.env.HOME || homedir();
}

function codexHome(): string {
  return process.env.CODEX_HOME || join(homeDir(), ".codex");
}

function copilotHome(): string {
  return process.env.COPILOT_HOME || join(homeDir(), ".copilot");
}

/** An existing opencode.jsonc next to the opencode.json path wins. */
function opencodeFile(dir: string): string {
  const jsonc = join(dir, "opencode.jsonc");
  return existsSync(jsonc) ? jsonc : join(dir, "opencode.json");
}

const stdio = (command: readonly string[]) => ({ command: command[0], args: command.slice(1) });

export function location(target: Target, scope: Scope, root: string): ConfigLocation {
  const home = homeDir();
  const g = scope === "global";
  const json = (file: string, key: readonly string[] = ["mcpServers", "skim"], entry: ConfigLocation["entry"] = stdio): ConfigLocation => ({ target, scope, file, format: "json", key, entry });
  switch (target) {
    case "claude-code":
      return json(g ? join(home, ".claude.json") : join(root, ".mcp.json"));
    case "cursor":
      return json(join(g ? home : root, ".cursor", "mcp.json"));
    case "gemini":
      return json(join(g ? home : root, ".gemini", "settings.json"));
    case "codex":
      return { target, scope, file: join(g ? codexHome() : join(root, ".codex"), "config.toml"), format: "toml", key: ["mcp_servers.skim"], entry: stdio };
    case "copilot":
      return json(g ? join(copilotHome(), "mcp-config.json") : join(root, ".mcp.json"));
    case "devin":
      return json(g ? join(home, ".config", "devin", "mcp_config.json") : join(root, ".devin", "mcp_config.json"));
    case "opencode":
      return json(opencodeFile(g ? join(home, ".config", "opencode") : root), ["mcp", "servers", "skim"], (command) => ({ type: "local", command: [...command] }));
  }
}
