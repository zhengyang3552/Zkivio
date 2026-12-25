// 各 CLI 的展示名。后端返回的是 `RuntimeAgentDef.id`。
const AGENT_LABELS: Record<string, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  gemini: 'Gemini CLI',
  grok: 'Grok',
  hermes: 'Hermes',
  kimi: 'Kimi Code',
  opencode: 'OpenCode',
  pi: 'Pi',
  dsh: 'DeepSeek Harness',
  antigravity: 'Antigravity CLI',
  cursor: 'Cursor',
}

export function externalAgentLabel(agentId: string) {
  return Object.hasOwn(AGENT_LABELS, agentId) ? AGENT_LABELS[agentId] : agentId
}
