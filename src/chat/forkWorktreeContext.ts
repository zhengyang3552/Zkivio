import { createContext } from 'react'

export interface ForkWorktreeConfig {
  /** 当前工作目录存在未提交改动时，提示新工作树仅包含最新提交。 */
  dirty: boolean
  /** 多仓项目选中子仓相对路径；主仓或已在 worktree 时为 null。 */
  repository: string | null
}

/** 由 MessageList 提供一次 Git 状态；非 Git 项目或无写权限时为 null，点击「建分支」直接执行不弹窗。 */
export const ForkWorktreeContext = createContext<ForkWorktreeConfig | null>(null)
