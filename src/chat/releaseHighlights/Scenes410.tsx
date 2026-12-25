import type { ReactNode } from 'react'
import {
  ArchiveRestore,
  AtSign,
  Blocks,
  CircleCheck,
  FileImage,
  FileText,
  Gauge,
  Laptop,
  MessageSquareQuote,
  Puzzle,
  Server,
  ShieldCheck,
  Smartphone,
  Sparkles,
  Terminal,
  Wrench,
} from 'lucide-react'
import type { Lang } from '../../components/i18n'
import { ImPlatformGlyph } from '../../settings/public/icons'
import { RealMomoGlyph } from './PreviewVisuals'
import './scenes410.css'

type Props = { lang: Lang }

function Scene({ tone, children }: { tone: string; children: ReactNode }) {
  return (
    <div aria-hidden="true" className={`rh410 rh410-${tone}`}>
      <div className="rh410-frame">{children}</div>
    </div>
  )
}

export function GroupRoomScene({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="groups">
      <div className="rh410-paper rh410-room-card">
        <div className="rh410-room-head">
          <div className="rh410-row">
            <div className="rh410-avatar-stack">
              <span className="rh410-avatar-chip">
                <RealMomoGlyph mascotId="fox" toneClass="kv-rh-tone-orange" />
              </span>
              <span className="rh410-avatar-chip">
                <RealMomoGlyph mascotId="owl" toneClass="kv-rh-tone-violet" />
              </span>
              <span className="rh410-avatar-chip">
                <RealMomoGlyph mascotId="dolphin" toneClass="kv-rh-tone-cobalt" />
              </span>
            </div>
            <strong>{zh ? '发版评审群' : 'Release Review Room'}</strong>
          </div>
          <span className="rh410-hop-pill">
            <Sparkles />
            {zh ? '自动接力 2/6' : 'Relay 2/6'}
          </span>
        </div>

        <div className="rh410-room-msg">
          <div className="rh410-room-avatar">
            <RealMomoGlyph mascotId="fox" toneClass="kv-rh-tone-orange" />
          </div>
          <div>
            <strong>{zh ? '架构师 · Claude Code' : 'Architect · Claude Code'}</strong>
            <p>
              {zh ? '协议字段已对齐，请 ' : 'Schemas aligned, '}
              <span className="rh410-mention">{zh ? '@审查员' : '@Reviewer'}</span>
              {zh ? ' 核验跨端边界测试。' : ' verify cross-device tests.'}
            </p>
          </div>
        </div>

        <div className="rh410-room-msg is-reply">
          <div className="rh410-room-avatar">
            <RealMomoGlyph mascotId="owl" toneClass="kv-rh-tone-violet" />
          </div>
          <div>
            <strong>{zh ? '审查员 · Kivio Agent' : 'Reviewer · Kivio Agent'}</strong>
            <p>{zh ? '收到，正在检查直连与群聊回归用例…' : 'On it — running direct-link & room checks…'}</p>
          </div>
        </div>
      </div>

      <div className="rh410-paper rh410-dock-card">
        <div className="rh410-dock-head">
          <span className="rh410-row" style={{ fontWeight: 650 }}>
            <ShieldCheck />
            {zh ? '群内工具审批 · 审查员' : 'Inline approval · Reviewer'}
          </span>
          <span>{zh ? '待确认' : 'Pending'}</span>
        </div>
        <div className="rh410-dock-cmd">
          <span>cargo test -p kivio-remote</span>
          <span className="rh410-approve-pill">{zh ? '允许' : 'Approve'}</span>
        </div>
      </div>
    </Scene>
  )
}

export function LanLinkScene({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="link">
      <div className="rh410-paper rh410-route-card">
        <div className="rh410-route-top">
          <strong>{zh ? '多设备统一连接' : 'Unified Multi-Device Link'}</strong>
          <span className="rh410-live-badge">
            <i />
            {zh ? 'SSE 实时在线' : 'SSE live'}
          </span>
        </div>

        <div className="rh410-device-bridge">
          <div className="rh410-node">
            <Laptop />
            <div>
              <span>MacBook</span>
              <span className="rh410-node-sub">{zh ? '局域网直连' : 'LAN direct'}</span>
            </div>
          </div>

          <span className="rh410-fp-pill">
            <ShieldCheck />
            <span>sha256:9f…4c</span>
          </span>

          <div className="rh410-node" style={{ justifyContent: 'flex-end' }}>
            <Smartphone />
            <div>
              <span>{zh ? '手机 / 副机' : 'Mobile / PC'}</span>
              <span className="rh410-node-sub">LAN HTTPS</span>
            </div>
          </div>
        </div>

        <div className="rh410-route-tags">
          <span className="rh410-mini-tag">Tailscale HTTPS</span>
          <span className="rh410-mini-tag">{zh ? '免配证书指纹' : 'Pinned LAN TLS'}</span>
          <span className="rh410-mini-tag">{zh ? '登录即注册' : 'Auto-enroll'}</span>
        </div>
      </div>

      <div className="rh410-paper rh410-peer-dm-card">
        <div className="rh410-peer-dm-head">
          <Server />
          <span>{zh ? '跨机 Bot 私聊 · Mac → Win' : 'Cross-Device Bot DM · Mac → Win'}</span>
        </div>
        <p>{zh ? 'Windows 打包校验已通过，SHA-256 已自动回传主话题。' : 'Windows installer checks passed; SHA-256 returned automatically.'}</p>
        <div className="rh410-peer-dm-meta">
          <CircleCheck />
          <span>{zh ? '全权配对设备自动同步互信' : 'Auto-synced bidirectional peer trust'}</span>
        </div>
      </div>
    </Scene>
  )
}

export function QuotesContextScene({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="quotes">
      <div className="rh410-paper rh410-doc-card">
        <strong>{zh ? '并发任务调度设计' : 'Task queue architecture'}</strong>
        <p className="rh410-doc-line">
          {zh ? '1. 入口接收请求并分配唯一执行序号。' : '1. Assign a monotonic sequence ID on intake.'}
        </p>
        <div className="rh410-highlight-block">
          {zh ? '2. 同步等待所有子任务结束后再返回结果。' : '2. Block synchronously until all child jobs finish.'}
        </div>
      </div>

      <div className="rh410-paper rh410-note-pop">
        <div className="rh410-note-tag">
          <MessageSquareQuote />
          <span>{zh ? '逐段引用批注' : 'Paragraph annotation'}</span>
        </div>
        <p>{zh ? '这里改为异步事件唤醒，避免阻塞主对话队列。' : 'Switch to async wakeups so the main queue never blocks.'}</p>
      </div>

      <div className="rh410-paper rh410-composer-card">
        <div className="rh410-composer-pills">
          <span className="rh410-ref-pill">
            <AtSign />
            <span>{zh ? '数据库迁移方案' : 'DB migration chat'}</span>
          </span>
          <span className="rh410-ref-pill is-sideask">
            <Sparkles />
            <span>{zh ? '旁路提问 · 高推理' : 'Side Ask · High'}</span>
          </span>
        </div>
        <div className="rh410-composer-input">
          {zh ? '结合批注和历史结论，输出最终改动清单…' : 'Apply my notes with the referenced thread…'}
        </div>
      </div>
    </Scene>
  )
}

export function SidebarBackupScene({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="workbench">
      <div className="rh410-paper rh410-sidebar-card">
        <strong>{zh ? '自定义侧栏入口' : 'Custom sidebar'}</strong>
        <div className="rh410-center-row is-active">
          <Puzzle />
          <span>{zh ? '插件中心' : 'Plugins'}</span>
          <span className="rh410-center-badge">50</span>
        </div>
        <div className="rh410-center-row">
          <Wrench />
          <span>{zh ? '技能中心' : 'Skills'}</span>
          <span className="rh410-center-badge">14</span>
        </div>
        <div className="rh410-center-row">
          <Blocks />
          <span>MCP</span>
          <span className="rh410-center-badge">6</span>
        </div>
      </div>

      <div className="rh410-paper rh410-backup-card">
        <div className="rh410-backup-head">
          <ArchiveRestore />
          <span>{zh ? '全量备份 · 合并导入' : 'Backup · Merge Import'}</span>
        </div>
        <div className="rh410-merge-stat">
          <span>{zh ? '新增导入对话' : 'Imported chats'}</span>
          <strong>+42</strong>
        </div>
        <div className="rh410-merge-stat">
          <span>{zh ? '保留现有历史与附件' : 'Existing history kept'}</span>
          <CircleCheck style={{ color: '#15803d' }} />
        </div>
      </div>

      <div className="rh410-paper rh410-cache-pill">
        <Gauge />
        <span>{zh ? 'FTS5 全文索引与分级缓存 · 一键清理' : 'FTS5 search & rebuildable caches'}</span>
      </div>
    </Scene>
  )
}

const IM_PLATFORMS = ['wechat', 'feishu', 'qq', 'telegram', 'slack', 'discord'] as const
const CLI_NAMES = ['Claude Code', 'Codex', 'Pi', 'Antigravity', 'DSH 0.3'] as const

export function CliAndImScene({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="im-cli">
      <div className="rh410-im-row">
        {IM_PLATFORMS.map((platform) => (
          <span className="rh410-tile" key={platform}>
            <ImPlatformGlyph platform={platform} size={25} />
          </span>
        ))}
      </div>

      <div className="rh410-paper rh410-deliver-card">
        <div className="rh410-deliver-head">
          <div className="rh410-deliver-title">
            <span className="rh410-deliver-avatar">
              <RealMomoGlyph mascotId="sprout" toneClass="kv-rh-tone-teal" />
            </span>
            <span>{zh ? '周报助手 · IM 主动送达' : 'Report Bot · IM Delivery'}</span>
          </div>
          <span className="rh410-sent-badge">
            <CircleCheck />
            {zh ? '已送达 QQ / 飞书' : 'Sent to QQ & Feishu'}
          </span>
        </div>
        <div className="rh410-file-row">
          <div className="rh410-file-chip">
            <FileImage />
            <span>metrics-chart.png</span>
          </div>
          <div className="rh410-file-chip">
            <FileText />
            <span>summary.pdf</span>
          </div>
        </div>
      </div>

      <div className="rh410-paper rh410-cli-card">
        <div className="rh410-cli-head">
          <Terminal />
          <span>{zh ? '外部 CLI 适配器同步升级' : 'Refreshed Local CLI Adapters'}</span>
        </div>
        <div className="rh410-cli-pills">
          {CLI_NAMES.map((name) => (
            <span className="rh410-cli-pill" key={name}>
              {name}
            </span>
          ))}
        </div>
      </div>
    </Scene>
  )
}
