import type { ReleaseHighlightEntry } from './catalog'
import {
  BranchesScene,
  DirectPairScene,
  EmblemsScene,
  LongChatScene,
  McpAndImScene,
} from './Scenes409'

export const whatsNew409: ReleaseHighlightEntry = {
  id: 'release-4.0.9-worktree-link',
  version: '4.0.9',
  slides: [
    {
      eyebrow: { zh: 'v4.0.9 · 分支与工作树', en: 'v4.0.9 · Branches & Worktrees' },
      title: { zh: '回复建分支，分开改代码', en: 'Branch off with a separate worktree' },
      paragraphs: [
        {
          zh: '想同时试两种改法？在回复下方点「建分支」，顺手新建一个 Git 工作树，两边同时改代码也不冲突。',
          en: 'Trying two ideas at once? Click Branch under any reply and create a new Git worktree so parallel edits stay separate.',
        },
      ],
      features: [
        {
          title: { zh: '新建独立工作树', en: 'Create a dedicated worktree' },
          desc: {
            zh: '选择「建分支并新建工作树」，自动基于当前提交切出新分支和独立目录。',
            en: 'Choose Branch into a new worktree to check out a fresh Git branch and folder automatically.',
          },
        },
        {
          title: { zh: '侧栏自动收拢分支', en: 'Branches stay grouped' },
          desc: {
            zh: '来自同一对话的分支会折在主对话下方，点一下就能展开或收起。',
            en: 'Branches from the same conversation nest neatly under the main thread in the sidebar.',
          },
        },
        {
          title: { zh: '中途直接发回文件', en: 'Send files mid-turn' },
          desc: {
            zh: 'Agent 运行过程中生成的文件和报告，可以直接发到当前对话里查看。',
            en: 'Agents can deliver generated files and reports into the chat before finishing the turn.',
          },
        },
      ],
      visual: { kind: 'custom', render: (lang) => <BranchesScene lang={lang} /> },
      secondaryLabel: { zh: '跳过', en: 'Skip' },
    },
    {
      eyebrow: { zh: '多设备连接 · Kivio Link', en: 'Multi-Device · Kivio Link' },
      title: { zh: '多台设备连接，又快又稳', en: 'Faster, steadier multi-device link' },
      paragraphs: [
        {
          zh: '全面优化 Kivio Link 传输与重连：远程切项目不卡顿，合盖唤醒、切网或开启代理都能自动连回。',
          en: 'Upgraded Kivio Link transport and recovery so remote work stays responsive across sleeps, Wi-Fi switches and proxies.',
        },
      ],
      features: [
        {
          title: { zh: '远程操作不互相卡住', en: 'Responsive under heavy tasks' },
          desc: {
            zh: '慢请求与大传输独立排队，不再拖慢同一台电脑上的聊天、看代码和切换项目。',
            en: 'Slow requests and heavy transfers stay isolated so chatting, browsing files and switching projects stay snappy.',
          },
        },
        {
          title: { zh: '局域网与 Tailscale 直连', en: 'LAN discovery & Tailscale HTTPS' },
          desc: {
            zh: '自动发现同一局域网和 Tailscale 里的电脑，一键开启 HTTPS 就能扫码点对点直连。',
            en: 'Discovers nearby LAN and Tailscale computers automatically, with one-click HTTPS QR pairing.',
          },
        },
        {
          title: { zh: '切网秒恢复，原生支持代理', en: 'Auto-reconnect & proxy support' },
          desc: {
            zh: '休眠唤醒或换网后自动续上连接，不闪白、不重发；Kivio Link 隧道完整复用应用代理。',
            en: 'Reconnects smoothly after sleep or network changes without blanking, and routes Link tunnels through your proxy.',
          },
        },
      ],
      visual: { kind: 'custom', render: (lang) => <DirectPairScene lang={lang} /> },
    },
    {
      eyebrow: { zh: '多设备工作区 · 专属徽章', en: 'Workspaces · Device Emblems' },
      title: { zh: '哪台电脑在跑，一眼认出', en: 'Spot which computer owns each chat' },
      paragraphs: [
        {
          zh: '每台连接过的电脑都有固定的颜色和图形徽章，从侧栏到顶栏保持一致，不怕切错机器。',
          en: 'Each linked computer gets its own color and geometric badge across the sidebar, titlebar and model picker.',
        },
      ],
      features: [
        {
          title: { zh: '全界面统一设备徽章', en: 'Consistent device badges' },
          desc: {
            zh: '侧栏、顶栏、搜索框和模型选择器共用同一套配色与图形徽章，移上去即显示设备名。',
            en: 'Sidebar, titlebar, search and model picker share the same color and emblem with instant name tooltips.',
          },
        },
        {
          title: { zh: '文件夹角标看清在线状态', en: 'Online dots on project folders' },
          desc: {
            zh: '项目与集文件夹右下角标出所属设备颜色，实心是在线，空心圆环是离线。',
            en: 'Project and Set folders mark their host color in the corner—solid when online, hollow when offline.',
          },
        },
        {
          title: { zh: '按设备记住模型与草稿', en: 'Per-device models and drafts' },
          desc: {
            zh: '每台电脑独立保留各自的模型选择、CLI 额度、阅读位置和未发出的草稿，切回来接着写。',
            en: 'Keeps model choices, CLI quotas, scroll position and unsent drafts separate for every computer.',
          },
        },
      ],
      visual: { kind: 'custom', render: (lang) => <EmblemsScene lang={lang} /> },
    },
    {
      eyebrow: { zh: '长对话与旁路提问', en: 'Long Chats & Side Ask' },
      title: { zh: '对话再长，也能接着回答', en: 'Long chats compact and keep going' },
      paragraphs: [
        {
          zh: '聊到上下文快满时，不再报错停住。Kivio 会自动把早期内容整理成摘要，紧接着把回答写完。',
          en: 'When a long chat reaches the model limit, Kivio summarizes earlier turns automatically and finishes the reply.',
        },
      ],
      features: [
        {
          title: { zh: '超限立即压缩续答', en: 'Compact instead of failing' },
          desc: {
            zh: '遇到窗口写满直接触发摘要压缩，不再浪费时间做无效重试或切换密钥。',
            en: 'Compacts history right away on context limits instead of wasting time on doomed retries.',
          },
        },
        {
          title: { zh: '留住关键代码与近况', en: 'Keep recent code and context' },
          desc: {
            zh: '用大窗口模型提炼早期历史，同时为当前模型留足近期对话和输出空间。',
            en: 'Summarizes older turns while preserving recent messages and room for the next answer.',
          },
        },
        {
          title: { zh: '旁路提问切页不丢', en: 'Side Ask stays where you left it' },
          desc: {
            zh: '切换右侧面板页签后仍保留追问现场，点「引用回主对话」即可放回输入框。',
            en: 'Switching dock tabs keeps your Side Ask session alive, ready to quote back to chat.',
          },
        },
      ],
      visual: { kind: 'custom', render: (lang) => <LongChatScene lang={lang} /> },
    },
    {
      eyebrow: { zh: '消息渠道与远程 MCP', en: 'Messaging & Remote MCP' },
      title: { zh: '远程 MCP，点一下就连上', en: 'One-click MCP sign-in and steadier chat' },
      paragraphs: [
        {
          zh: '接入需要登录的远程 MCP 服务时，在浏览器确认授权就能连上；13 种消息渠道在代理环境下也更稳了。',
          en: 'Sign in to remote MCP servers right in your browser, with steadier connections across all 13 messaging channels.',
        },
      ],
      features: [
        {
          title: { zh: '免填密钥接入远程 MCP', en: 'Browser sign-in for remote MCP' },
          desc: {
            zh: '自动完成 OAuth 登录协商与续期，连接 Supabase 等远程服务不用手动填密钥。',
            en: 'Handles OAuth registration and token refresh automatically for services like Supabase.',
          },
        },
        {
          title: { zh: '内嵌页面默认更安全', en: 'Safer inline MCP pages' },
          desc: {
            zh: '对话里的 MCP 交互页面默认限制未知外联请求，关闭服务时立即断开后台连接。',
            en: 'Inline MCP Apps block undeclared external requests by default and close cleanly when disabled.',
          },
        },
        {
          title: { zh: '13 种消息渠道连接加固', en: 'Steadier 13 IM integrations' },
          desc: {
            zh: '微信、飞书、QQ、iMessage 等全部支持代理即时生效，并过滤点赞回声干扰。',
            en: 'Live proxy updates, rate-limit retries and cleaner iMessage filtering across all channels.',
          },
        },
      ],
      visual: { kind: 'custom', render: (lang) => <McpAndImScene lang={lang} /> },
      primaryCta: { label: { zh: '开始使用', en: 'Get Started' }, action: { kind: 'dismiss' } },
    },
  ],
}
