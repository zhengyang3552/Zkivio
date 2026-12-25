import { useCallback, useEffect, useRef, useState } from 'react'
import { Settings2, Check, CornerDownLeft, Ellipsis, Folder, FolderPlus, GitBranch, GitFork, Search, X } from 'lucide-react'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { useLang, useT } from '../../components/i18n'
import { Input } from '../../settings/public/controls'
import { chatApi } from '../api'
import { dockApi } from '../dock/api'
import { useGitBadge } from '../dock/useGitBadge'
import { WorkspacePickerMenu } from '../dock/WorkspacePanelParts'
import { useSidebarDevices } from '../devices/useSidebarDevices'
import { scopedEntityKey } from '../../environment-runtime/public/index'
import { repositoryLabel, type ProjectRepositories } from '../dock/useProjectRepositories'
import { ProjectDevelopmentDialog } from '../ProjectDevelopmentDialog'
import { useDockCapabilities } from '../dock/useDockCapabilities'
import { ProjectIcon } from '../ProjectIcon'
import { ProjectEnvironmentBadge } from '../devices/MultiMachineEnvironmentBadge'
import type { ChatProject } from '../types'

export interface ComposerWorkspaceSelection {
  project: ChatProject | null
  repositories?: ProjectRepositories
  worktree: boolean
  onSelectProject: (project: ChatProject | null) => void
  onCreateProject: () => void
  onWorktreeChange: (value: boolean) => void
}

const row = 'kv-menu-row kv-menu-row--lg hover:bg-[var(--theme-surface-hover)] focus-visible:bg-[var(--theme-surface-hover)]'

function ProjectChoices({ project, onSelect, onCreate }: {
  project: ChatProject | null
  onSelect: (project: ChatProject | null) => void
  onCreate: () => void
}) {
  const t = useT()
  const [projects, setProjects] = useState<ChatProject[] | null>(null)
  const [query, setQuery] = useState('')
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    let current = true
    void chatApi.getProjects().then(list => { if (current) setProjects(list) }).catch(error => {
      if (current) {
        setFailed(true)
        notifyError(String(error))
      }
    })
    return () => { current = false }
  }, [])
  const { devices, owner: editorId } = useSidebarDevices(true)
  const linked = devices.flatMap(host => host.ready ? (host.snapshot?.projects ?? [])
    .filter(item => item.archivedAt == null)
    .map((item): ChatProject => ({
      id: item.id, name: item.name, color: item.color, environmentId: host.environmentId,
      root_path: item.workspaceRoot, created_at: 0, updated_at: 0,
    })) : [])
  const needle = query.trim().toLowerCase()
  const matches = (projects || linked.length ? [...(projects ?? []), ...linked] : undefined)?.filter(p => [p.name, p.root_path ?? p.rootPath].some(value => value?.toLowerCase().includes(needle)))
  return <>
    <label className="flex h-9 items-center gap-2 border-b border-[var(--theme-surface-border)] px-2.5 text-[var(--text-muted)]">
      <Search size={14} />
      <input value={query} onChange={e => setQuery(e.target.value)} placeholder={t.chatSearchProjects}
        aria-label={t.chatSearchProjects} className="min-w-0 flex-1 bg-transparent text-[13px] text-[var(--text)] outline-none"
        onKeyDown={e => { if (e.key === 'Enter' && !e.nativeEvent.isComposing && matches?.length === 1) onSelect(matches[0]) }} />
    </label>
    <div className="custom-scrollbar max-h-44 overflow-y-auto py-1">
      {matches?.map(p => {
        const path = p.root_path ?? p.rootPath
        const owner = p.environment_id || p.environmentId || editorId
        const selected = project?.id === p.id && owner === editorId
        return <button key={scopedEntityKey(owner, p.id)} type="button" role="menuitemradio" aria-checked={selected}
          title={path || p.name} onClick={() => onSelect(p)} className={row + (selected ? ' bg-[var(--theme-surface-hover)]' : '')}>
          <ProjectIcon name={p.name} color={p.color} />
          <span className="min-w-0 flex-1 truncate">{p.name}</span>
          {path && <span dir="rtl" className="max-w-[46%] truncate text-left text-[11px] text-[var(--text-muted)]"><bdi dir="ltr">{path}</bdi></span>}
          {selected && <Check size={14} />}
          <ProjectEnvironmentBadge project={p} />
        </button>
      })}
      {!matches?.length && <p role="status" className="px-2.5 py-2 text-xs text-[var(--text-muted)]">
        {failed ? t.chatSidebarLoadFailed : !projects ? t.chatLoadingProjects : needle ? t.chatNoMatchingProjects : t.chatNoProjects}
      </p>}
    </div>
    <div className="border-t border-[var(--theme-surface-border)] pt-1">
      <button type="button" role="menuitem" className={row} onClick={onCreate}><FolderPlus size={15} />{t.chatNewProject}</button>
      <button type="button" role="menuitemradio" aria-checked={!project} className={row} onClick={() => onSelect(null)}>
        <X size={15} /><span className="flex-1">{t.chatWorkWithoutProject}</span>{!project && <Check size={14} />}
      </button>
    </div>
  </>
}

export function ComposerWorkspacePicker({ project, repositories, worktree, disabled, onBranchBusy, onSelectProject, onCreateProject, onWorktreeChange }:
  ComposerWorkspaceSelection & { disabled: boolean; onBranchBusy: (busy: boolean) => void }) {
  const t = useT()
  const [menu, setMenu] = useState<'projects' | 'git' | 'branch' | null>(null)
  const gitOpen = menu === 'git' || menu === 'branch'
  const [name, setName] = useState('')
  const projectAnchor = useRef<HTMLDivElement>(null)
  const gitAnchor = useRef<HTMLDivElement>(null)
  const close = useCallback(() => setMenu(null), [])
  const projectRoot = project?.root_path ?? project?.rootPath ?? ''
  const root = repositories?.selected || projectRoot
  const { state, loading, applyMutationState } = useGitBadge(root)
  const zh = useLang() === 'zh'
  const [editing, setEditing] = useState(false)
  const rights = useDockCapabilities(root)
  const gitReady = Boolean(root) && rights.gitWrite && state?.status === 'ready'
  const unavailableHint = !root ? t.chatPickFolderFirst
    : rights.loading ? t.dockLoading
    : !rights.gitWrite ? (zh ? '当前连接没有 Git 写入权限' : 'Git write access unavailable')
    : state?.status === 'not_repo' ? t.dockGitNotRepo
    : loading ? t.dockLoading : t.chatGitStatusUnavailable
  const branch = state?.status === 'ready' ? state.head : null
  const createBranch = async () => {
    if (disabled || !name.trim() || !gitReady) return
    onBranchBusy(true)
    try {
      const result = await dockApi.gitCreateBranch(root, name.trim())
      applyMutationState(result.state)
      if (!result.ok) throw new Error(result.message)
      setName('')
      close()
    } catch (error) {
      notifyError(String(error))
    } finally {
      onBranchBusy(false)
    }
  }
  return <div className="ml-1 flex max-w-full items-center rounded-full bg-[var(--theme-surface-muted)] px-1">
    <div ref={projectAnchor} className="min-w-0">
      <Button size="sm" variant="ghost" disabled={disabled} aria-haspopup="menu" aria-expanded={menu === 'projects'}
        title={project ? (root || project.name) : t.chatChooseProject} onClick={() => setMenu(menu === 'projects' ? null : 'projects')}>
        <Folder size={14} /><span className="max-w-28 truncate">{project?.name ?? t.chatChooseProject}</span>
      </Button>
      {menu === 'projects' && !disabled && <WorkspacePickerMenu anchor={projectAnchor} preferredWidth={284} preferAbove onClose={close}>
        <ProjectChoices project={project} onSelect={next => { close(); if (next?.id !== project?.id || (next?.environmentId ?? next?.environment_id) !== (project?.environmentId ?? project?.environment_id)) onSelectProject(next) }}
          onCreate={() => { close(); onCreateProject() }} />
      </WorkspacePickerMenu>}
    </div>
    {project && <div ref={gitAnchor} className="flex items-center">
      <IconButton size="xs" shape="circle" variant="ghost" disabled={disabled} aria-haspopup="menu" aria-expanded={gitOpen}
        label={`${t.workspaceItemBranch} / ${t.chatIsolatedWorktree}`}
        title={worktree ? t.chatWorktreeOnSend : [t.workspaceItemBranch, branch].filter(Boolean).join(' · ')}
        onClick={() => setMenu(gitOpen ? null : 'git')}>
        <Ellipsis size={16} aria-hidden="true" />
      </IconButton>
      {menu === 'git' && <WorkspacePickerMenu anchor={gitAnchor} preferredWidth={repositories && repositories.repositories.length > 1 ? 248 : 192} preferAbove onClose={close}>
        {repositories && repositories.repositories.length > 1 && <>
          <p className="px-2 py-1 text-xs text-[var(--text-muted)]">{zh ? '工作树只为选中的仓库创建' : 'New worktrees use the selected repository only'}</p>
          {repositories.repositories.map(path => <button key={path} role="menuitemradio" type="button"
            className="kv-menu-item" disabled={disabled} aria-checked={path === root} title={path}
            onClick={() => repositories.select(path)}>
            <Folder /><span className="min-w-0 flex-1 truncate">{repositoryLabel(projectRoot, path)}</span>
            {path === root && <Check size={14} />}
          </button>)}
        </>}
        {!gitReady && <p role="status" className="px-2 py-1 text-xs text-[var(--text-muted)]">{unavailableHint}</p>}
        <button type="button" role="menuitem" className="kv-menu-item" disabled={disabled || worktree || !gitReady}
          onClick={() => setMenu('branch')}>
          <GitBranch />{t.dockGitNewBranch}
        </button>
        <button type="button" role="menuitemcheckbox" aria-checked={worktree} disabled={disabled || (!gitReady && !worktree)} className="kv-menu-item"
          title={t.chatWorktreeOnSend}
          onClick={() => { onWorktreeChange(!worktree); close() }}>
          <GitFork /><span className="flex-1">{t.chatIsolatedWorktree}</span>
          {worktree && <Check size={14} />}
        </button>
        <button type="button" role="menuitem" className="kv-menu-item" disabled={disabled}
          onClick={() => { close(); setEditing(true) }}>
          <Settings2 />{zh ? '项目开发设置' : 'Project development'}
        </button>
      </WorkspacePickerMenu>}
      {editing && <ProjectDevelopmentDialog key={project.id} projectId={project.id} workdir={projectRoot}
        canWorktree={gitReady && projectRoot === root} onClose={() => setEditing(false)} />}
      {menu === 'branch' && <WorkspacePickerMenu anchor={gitAnchor} preferredWidth={208} preferAbove onClose={close}>
        <form className="kv flex items-center gap-1" onSubmit={e => { e.preventDefault(); void createBranch() }}>
          <div className="min-w-0 flex-1">
            <Input value={name} onChange={setName} aria-label={t.dockGitNewBranch}
              placeholder={t.dockGitNewBranchPlaceholder} disabled={disabled} />
          </div>
          <IconButton size="sm" variant="ghost" type="submit" label={t.chatCreateAndSwitchBranch} disabled={!name.trim() || disabled || !gitReady}>
            <CornerDownLeft size={14} />
          </IconButton>
        </form>
      </WorkspacePickerMenu>}
    </div>}
  </div>
}
