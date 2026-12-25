import type { ReactNode } from 'react'
import { ArrowDown, BookOpen, Check, CircleCheck, FileCode2, Laptop, MessageCircleQuestion, Monitor, MousePointer2, Search, WandSparkles } from 'lucide-react'
import type { Lang } from '../../components/i18n'
import { ImPlatformGlyph } from '../../settings/public/icons'
import github from '../../../src-tauri/resources/plugins/icons/github.png'
import figma from '../../../src-tauri/resources/plugins/icons/figma.png'
import notion from '../../../src-tauri/resources/plugins/icons/notion.png'
import devices from './devices408.svg'
import { RealMomoGlyph } from './PreviewVisuals'
import './scenes408.css'

type Props = { lang: Lang }

function Scene({ tone, children }: { tone: string; children: ReactNode }) {
  return (
    <div aria-hidden="true" className={`rh408 rh408-${tone}`}>
      <div className="rh408-frame">{children}</div>
    </div>
  )
}

export function Devices({ lang }: Props) {
  return (
    <Scene tone="devices">
      <img src={devices} alt="" />
      <div className="rh408-online"><i />{lang === 'zh' ? '设备已连接' : 'Devices connected'}</div>
    </Scene>
  )
}

export function Teammates({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="bots">
      <div className="rh408-paper rh408-profile">
        <div className="rh408-mascot"><RealMomoGlyph mascotId="fox" toneClass="kv-rh-tone-orange" /></div>
        <strong>{zh ? '研究助理' : 'Research Bot'}</strong>
        <div><BookOpen />{zh ? '知识库 · 行业研究' : 'Industry research'}</div>
        <div><WandSparkles />{zh ? '技能 · 撰写周报' : 'Weekly brief'}</div>
      </div>
      <div className="rh408-paper rh408-handoff">
        <div className="rh408-row">
          <div className="rh408-peer"><RealMomoGlyph mascotId="sprout" toneClass="kv-rh-tone-teal" /></div>
          <strong>{zh ? '复核助手' : 'Review Bot'}</strong>
          <span className="rh408-sub"><Monitor />Studio</span>
        </div>
        <p>{zh ? '核对了 6 条引用，周报可以发了。' : 'All 6 sources checked. Ready to share.'}</p>
        <small><CircleCheck />{zh ? '已回复原话题' : 'Replied to original topic'}</small>
      </div>
    </Scene>
  )
}

const channels = [
  ['wechat', 'feishu', 'wecom', 'qq', 'telegram', 'dingtalk', 'slack'],
  ['discord', 'kook', 'imessage', 'mattermost', 'onebot', 'matrix'],
] as const

export function Channels({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="channels">
      <div className="rh408-network">
        {channels.map(row => <div key={row[0]}>{row.map(platform => (
          <span className="rh408-paper" key={platform}><ImPlatformGlyph platform={platform} size={32}/></span>
        ))}</div>)}
      </div>
      <div className="rh408-sent">{zh ? '昨天改了什么？' : 'What changed yesterday?'}</div>
      <div className="rh408-answer">
        <div className="rh408-peer"><RealMomoGlyph mascotId="dolphin" toneClass="kv-rh-tone-cobalt" /></div>
        <div className="rh408-paper">
          <strong>{zh ? '研发助手' : 'Dev Bot'}</strong>
          <p>{zh ? '修复了登录超时，补了 3 个测试。' : 'Fixed login timeouts and added 3 tests.'}</p>
        </div>
      </div>
    </Scene>
  )
}

export function Plugins({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="plugins">
      <div className="rh408-paper rh408-store">
        <strong>{zh ? '插件市场' : 'Plugin marketplace'}</strong>
        <div className="rh408-search"><Search />{zh ? '搜索插件' : 'Search plugins'}</div>
        {[[github, 'GitHub'], [figma, 'Figma'], [notion, 'Notion']].map(([src, name]) =>
          <div className="rh408-row" key={name}><img src={src} alt="" />{name}</div>)}
      </div>
      <div className="rh408-paper rh408-install">
        <div className="rh408-row"><img src={github} alt="" /><strong>GitHub</strong></div>
        <p>{zh ? '安装到' : 'Install on'}</p>
        <div className="rh408-row"><Laptop />MacBook</div>
        <div className="rh408-row"><Monitor />Studio<Check /></div>
        <MousePointer2 className="rh408-pointer" fill="currentColor" />
      </div>
    </Scene>
  )
}

export function Coding({ lang }: Props) {
  const zh = lang === 'zh'
  return (
    <Scene tone="code">
      <div className="rh408-paper rh408-diff">
        <div className="rh408-row"><FileCode2 />client.ts</div>
        <code>  async function load() {'{'}</code>
        <code>−   return fetch(url)</code>
        <code>+   return fetch(url, {'{'}</code>
        <code>+     <mark>signal: AbortSignal.timeout(5000)</mark></code>
        <code>+   {'})'}</code>
        <code>  {'}'}</code>
      </div>
      <div className="rh408-paper rh408-side">
        <strong><MessageCircleQuestion />{zh ? '旁路提问' : 'Side Ask'}</strong>
        <p>{zh ? '这行代码改了什么？' : 'What does this change?'}</p>
        <p>{zh ? '给请求加了 5 秒的超时限制，超时就自动取消。' : 'The request now has a 5-second timeout. After that it stops.'}</p>
        <small><ArrowDown />{zh ? '带回主对话' : 'Add to chat'}</small>
      </div>
    </Scene>
  )
}
