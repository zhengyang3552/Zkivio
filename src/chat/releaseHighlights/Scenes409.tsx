import type { ReactNode } from 'react'
import {
  ArrowDown,
  Check,
  ChevronDown,
  CircleCheck,
  FileText,
  Folder,
  GitBranch,
  GitFork,
  MessageCircleQuestion,
  MousePointer2,
  RefreshCw,
  ShieldCheck,
  Sparkles,
} from 'lucide-react'
import cloudflare from '../../../src-tauri/resources/plugins/icons/cloudflare.svg'
import github from '../../../src-tauri/resources/plugins/icons/github.png'
import linear from '../../../src-tauri/resources/plugins/icons/linear.png'
import notion from '../../../src-tauri/resources/plugins/icons/notion.png'
import sentry from '../../../src-tauri/resources/plugins/icons/sentry.svg'
import supabase from '../../../src-tauri/resources/plugins/icons/supabase.svg'
import { DeviceEmblem } from '../../components/DeviceGlyph'
import type { Lang } from '../../components/i18n'
import { ImPlatformGlyph } from '../../settings/public/icons'
import linkIllustration from './link409.svg'
import { RealMomoGlyph } from './PreviewVisuals'
import './scenes409.css'

type Props = { lang: Lang }

const DEVICE_IDS = ['macbook', 'studio', 'windows'] as const

function Scene({ tone, children }: { tone: string; children: ReactNode }) {
  return (
    <div aria-hidden="true" className={`rh409 rh409-${tone}`}>
      <div className="rh409-frame">{children}</div>
    </div>
  )
}

export function BranchesScene({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="branches">
      <div className="rh409-paper rh409-branch-sheet">
        <strong>{zh ? '重构登录流程' : 'Refactor login flow'}</strong>
        <div className="rh409-branch-count">
          <ChevronDown />
          <span>{zh ? '2 条分支对话' : '2 branch chats'}</span>
        </div>
        <div className="rh409-branch-kids">
          <div className="rh409-branch-item">
            <span>{zh ? '保留旧密码登录' : 'Keep password login'}</span>
          </div>
          <div className="rh409-branch-item is-active">
            <span>{zh ? '改用通行密钥' : 'Switch to Passkeys'}</span>
            <span className="rh409-wt-pill">wt/passkey</span>
          </div>
        </div>
      </div>

      <div className="rh409-paper rh409-fork-pop">
        <div className="rh409-fork-choice">
          <GitFork />
          <span>{zh ? '直接建分支' : 'Branch here'}</span>
        </div>
        <div className="rh409-fork-choice is-selected">
          <GitBranch />
          <span>{zh ? '建分支并新建工作树' : 'New Git worktree'}</span>
          <Check />
        </div>
        <MousePointer2 className="rh409-pointer" fill="currentColor" />
      </div>
    </Scene>
  )
}

export function DirectPairScene({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="direct">
      <img src={linkIllustration} alt="" />
      <div className="rh409-live-pill">
        <i />
        {zh ? 'Kivio Link · 多路稳连' : 'Kivio Link · Fast & steady'}
      </div>
      <div className="rh409-link-tag rh409-link-tag--left">
        <ShieldCheck />
        <span>{zh ? '局域网 / Tailscale' : 'LAN / Tailscale'}</span>
      </div>
      <div className="rh409-link-tag rh409-link-tag--right">
        <RefreshCw />
        <span>{zh ? '代理与断线自愈' : 'Proxy & auto-resume'}</span>
      </div>
    </Scene>
  )
}

export function EmblemsScene({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="emblems">
      <div className="rh409-paper rh409-folders-card">
        <div className="rh409-emblem-trio">
          <DeviceEmblem environmentId="macbook" allIds={DEVICE_IDS} size={34} online />
          <DeviceEmblem environmentId="studio" allIds={DEVICE_IDS} size={34} online />
          <DeviceEmblem environmentId="windows" allIds={DEVICE_IDS} size={34} online={false} />
        </div>
        <strong>{zh ? '项目与设备' : 'Projects & devices'}</strong>
        <div className="rh409-folder-row">
          <span className="rh409-folder-icon">
            <Folder />
            <i className="rh409-folder-dot" style={{ background: '#3b82f6' }} />
          </span>
          <span>kivio-desktop</span>
          <span className="rh409-folder-host">MacBook</span>
        </div>
        <div className="rh409-folder-row">
          <span className="rh409-folder-icon">
            <Folder />
            <i className="rh409-folder-dot" style={{ background: '#10b981' }} />
          </span>
          <span>model-trainer</span>
          <span className="rh409-folder-host">Studio</span>
        </div>
      </div>

      <div className="rh409-paper rh409-resume-sheet">
        <div className="rh409-row">
          <DeviceEmblem environmentId="studio" allIds={DEVICE_IDS} size={24} online />
          <strong>Studio</strong>
        </div>
        <p>{zh ? '已恢复上次的模型、位置和草稿。' : 'Restored your model, position and draft.'}</p>
        <div className="rh409-ok-line">
          <CircleCheck />
          <span>{zh ? '各台电脑状态独立保存' : 'Saved separately per computer'}</span>
        </div>
      </div>
    </Scene>
  )
}

export function LongChatScene({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="compact">
      <div className="rh409-paper rh409-chat-card">
        <div className="rh409-chat-head">
          <strong>{zh ? '数据库迁移方案' : 'Database migration'}</strong>
          <span className="rh409-meter-pill">{zh ? '上下文 98% → 34%' : 'Context 98% → 34%'}</span>
        </div>
        <div className="rh409-old-turns">
          <div>{zh ? '第 1–28 轮 · 梳理旧表结构与索引…' : 'Turns 1–28 · Reviewed schema & indexes…'}</div>
        </div>
        <div className="rh409-fold-bar">
          <Sparkles />
          <span>{zh ? '已自动整理成摘要，继续回答' : 'Summarized automatically · Continuing'}</span>
        </div>
        <div className="rh409-live-reply">
          {zh ? '迁移脚本与回滚校验已全部写好：' : 'Migration script and rollback checks are ready:'}
        </div>
      </div>

      <div className="rh409-paper rh409-delivery-card">
        <div className="rh409-row" style={{ color: '#295cba', fontWeight: 650 }}>
          <MessageCircleQuestion />
          <span>{zh ? '旁路提问与文件' : 'Side Ask & files'}</span>
        </div>
        <div className="rh409-file-pill">
          <FileText />
          <span>migration-plan.md</span>
        </div>
        <div className="rh409-quote-link">
          <ArrowDown />
          <span>{zh ? '引用回主对话' : 'Quote back to chat'}</span>
        </div>
      </div>
    </Scene>
  )
}

const MCP_ICONS = [supabase, github, linear, notion, cloudflare, sentry] as const
const IM_PLATFORMS = ['wechat', 'feishu', 'qq', 'telegram', 'slack', 'imessage'] as const

export function McpAndImScene({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="mcp-im">
      <div className="rh409-constellation">
        <div>
          {MCP_ICONS.map((src, i) => (
            <span className="rh409-tile" key={i}>
              <img src={src} alt="" />
            </span>
          ))}
        </div>
        <div>
          {IM_PLATFORMS.map((platform) => (
            <span className="rh409-tile" key={platform}>
              <ImPlatformGlyph platform={platform} size={26} />
            </span>
          ))}
        </div>
      </div>

      <div className="rh409-paper rh409-oauth-banner">
        <CircleCheck />
        <span>{zh ? '浏览器已授权 Supabase MCP' : 'Authorized Supabase MCP'}</span>
      </div>

      <div className="rh409-bot-card">
        <div className="rh409-bot-mascot">
          <RealMomoGlyph mascotId="dolphin" toneClass="kv-rh-tone-cobalt" />
        </div>
        <div className="rh409-paper rh409-bot-bubble">
          <strong>{zh ? '值班助手 · 微信 / iMessage' : 'Ops Bot · WeChat / iMessage'}</strong>
          <p>{zh ? '已查完线上表结构，代理切换后连接正常。' : 'Checked the live schema. Proxy switched cleanly.'}</p>
        </div>
      </div>
    </Scene>
  )
}
