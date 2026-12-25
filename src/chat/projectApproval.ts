import type { Settings } from '../api/tauri'

export function updateProjectApproval(settings: Settings, projectId: string, policy: string): Settings {
  const next = { ...settings.chatTools.projectApprovalPolicies }
  if (policy) next[projectId] = policy
  else delete next[projectId]
  return { ...settings, chatTools: { ...settings.chatTools, projectApprovalPolicies: next } }
}
