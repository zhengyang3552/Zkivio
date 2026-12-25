import type { ReleaseHighlightEntry } from './catalog'
import {
  CliAndImScene,
  GroupRoomScene,
  LanLinkScene,
  QuotesContextScene,
  SidebarBackupScene,
} from './Scenes410'

export const whatsNew410: ReleaseHighlightEntry = {
  id: 'release-4.1.0-bot-groups-lan-tls',
  version: '4.1.',
  slides: [
    {
      eyebrow: { zh: 'v4.1.0 · 数字员工群聊', en: 'v4.1.0 · Bot Group Rooms' },
      title: { zh: '拉个群，让数字员工接力协作', en: 'Put your Bots in one group chat' },
      paragraphs: [
        {
          zh: '把多位数字员工拉进同一个群聊房间，用 @ 点名或自动接力分工完成任务，支持独立子话题与 6 跳安全熔断。',
          en: 'Bring multiple Bots into a shared room for @mention handoffs and multi-member relays, with sub-threads and a 6-hop safety fuse.',
        },
      ],
      features: [
        {
          title: { zh: '多运行时同群混编', en: 'Mix built-in & local CLIs' },
          desc: {
            zh: '每位成员保留独立家目录、长期记忆与驱动代理，内置模型与本地 CLI 无缝协作。',
            en: 'Each member keeps its own home folder, memory and runtime — mixing Kivio Agent with any local CLI.',
          },
        },
        {
          title: { zh: '@点名与自动接力', en: '@Mentions & auto-handoffs' },
          desc: {
            zh: '支持主理模式、全体回复或仅提及触发，成员间可直接 @ 交接或发起群内任务。',
            en: 'Choose default lead, reply-all or mentions-only routing with seamless @Name relays inside the room.',
          },
        },
        {
          title: { zh: '6 跳熔断与底部审批栏', en: '6-hop fuse & inline approvals' },
          desc: {
            zh: '连续自动接力达到 6 跳自动暂停并可一键续跑，多成员工具审批集中在底部处理。',
            en: 'Automatic relays pause safely at 6 hops with one-click continue, and multi-Bot approvals dock neatly below.',
          },
        },
      ],
      visual: { kind: 'custom', render: (lang) => <GroupRoomScene lang={lang} /> },
      secondaryLabel: { zh: '跳过', en: 'Skip' },
    },
    {
      eyebrow: { zh: '多设备与跨机协作', en: 'Multi-Device & Peer Sync' },
      title: { zh: '局域网免配直连，跨机 Bot 互通', en: 'Zero-config LAN HTTPS & cross-device Bots' },
      paragraphs: [
        {
          zh: '同一局域网自动启用证书指纹加密直连，Kivio Link 支持实时目录推送，不同电脑上的数字员工也能直接私聊派工。',
          en: 'Auto-enables pinned-TLS HTTPS on your LAN, streams live presence over SSE, and connects Bots across paired machines.',
        },
      ],
      features: [
        {
          title: { zh: '局域网 HTTPS 指纹直连', en: 'Zero-config LAN Pinned-TLS' },
          desc: {
            zh: '开启远程访问即自动生成持久化证书指纹，电脑与手机均支持一键扫码端到端直连。',
            en: 'Generates a persistent leaf certificate fingerprint automatically for encrypted LAN direct routes on desktop and mobile.',
          },
        },
        {
          title: { zh: '登录即注册与 SSE 实时推送', en: 'Auto-enrollment & SSE presence' },
          desc: {
            zh: '登录 Kivio Link 自动绑定本机，新上线设备与状态变化通过 SSE 秒级同步，无需手动刷新。',
            en: 'Signing into Kivio Link enrolls your host automatically and pushes device online changes in real time.',
          },
        },
        {
          title: { zh: '跨设备 Bot 双向互通', en: 'Cross-device Bot DMs' },
          desc: {
            zh: '全权配对设备自动建立双向互信，不同电脑上的数字员工可直接私聊委派并回传结果。',
            en: 'Owner-paired hosts sync bidirectional peer trust automatically so Bots collaborate across machines.',
          },
        },
      ],
      visual: { kind: 'custom', render: (lang) => <LanLinkScene lang={lang} /> },
    },
    {
      eyebrow: { zh: '逐段批注与上下文引用', en: 'Inline Quotes & Context Mentions' },
      title: { zh: '划词逐段批注，@ 引用历史对话', en: 'Annotate replies & @mention past chats' },
      paragraphs: [
        {
          zh: '面对长篇回复不用从头复述，选中任意段落直接写批注；输入框键入 @ 即可把历史会话带入当前上下文。',
          en: 'Select any passage to attach focused review notes, or type @ in the composer to pull earlier conversations in as context.',
        },
      ],
      features: [
        {
          title: { zh: '逐段引用批注与原文定位', en: 'Paragraph notes & jump-to-source' },
          desc: {
            zh: '对多个片段分别添加修改意见并一次发给模型，点击引用卡片立刻跳回原位置。',
            en: 'Collect multiple inline review notes into one turn and click any quote chip to jump back to the original passage.',
          },
        },
        {
          title: { zh: '输入框 @ 引用历史对话', en: '@Mention previous threads' },
          desc: {
            zh: '在输入框输入 @ 模糊检索历史对话，将相关背景与结论无缝附入新提问。',
            en: 'Fuzzy-search past conversations with @ right in the composer to attach prior decisions cleanly.',
          },
        },
        {
          title: { zh: '旁路提问模型与回车偏好', en: 'Side Ask models & Enter steering' },
          desc: {
            zh: '旁路提问支持独立选择模型与思考力度，运行中可自定义 Enter 为即时引导或排队发送。',
            en: 'Pick dedicated models and reasoning effort in Side Ask, and choose whether Enter steers or queues mid-run.',
          },
        },
      ],
      visual: { kind: 'custom', render: (lang) => <QuotesContextScene lang={lang} /> },
    },
    {
      eyebrow: { zh: '工作台定制与备份提速', en: 'Workbench, Backup & Speed' },
      title: { zh: '侧栏自由定制，备份支持合并导入', en: 'Custom sidebar & mergeable backups' },
      paragraphs: [
        {
          zh: '插件、技能与 MCP 回归独立清爽中心并可自定义侧栏入口；全量备份支持无损合并导入，换机不覆盖现有数据。',
          en: 'Plugins, Skills and MCP return as dedicated centers with customizable sidebar shortcuts, alongside mergeable full backups.',
        },
      ],
      features: [
        {
          title: { zh: '自定义侧栏快捷入口', en: 'Customizable sidebar shortcuts' },
          desc: {
            zh: '按习惯挑选侧栏展示的扩展中心与顺序，插件、技能、MCP 独立管理互不拥挤。',
            en: 'Choose which extension centers appear in your sidebar and keep Plugins, Skills and MCP neatly separated.',
          },
        },
        {
          title: { zh: '全量备份无损合并导入', en: 'Merge-import full backups' },
          desc: {
            zh: '恢复备份时可将另一台设备的聊天记录与附件并入当前数据，不再强制清空覆盖。',
            en: 'Merge chat history and attachments from another machine’s full backup without overwriting local data.',
          },
        },
        {
          title: { zh: 'FTS5 全文索引与分级缓存', en: 'FTS5 search & rebuildable caches' },
          desc: {
            zh: '重构全文搜索、Git/PR、代码与公式渲染缓存，设置页支持随时查看容量并一键清理重建。',
            en: 'Faster FTS5 search, Git/PR and rendering caches with transparent inspection and one-click clear in Settings.',
          },
        },
      ],
      visual: { kind: 'custom', render: (lang) => <SidebarBackupScene lang={lang} /> },
    },
    {
      eyebrow: { zh: '消息渠道与 CLI 生态', en: 'IM Channels & CLI Ecosystem' },
      title: { zh: 'IM 交付本轮文件，CLI 全面焕新', en: 'In-turn IM file delivery & refreshed CLIs' },
      paragraphs: [
        {
          zh: '数字员工在聊天软件里可直接发回本轮生成的图片与文件；同步升级主流本地编码 CLI 适配与远端分级权限。',
          en: 'Bots deliver charts and files generated in the current turn directly to IM apps, paired with refreshed CLI adapters and tiered remote trust.',
        },
      ],
      features: [
        {
          title: { zh: 'IM 发送本轮图片与文件附件', en: 'Deliver in-turn images & files' },
          desc: {
            zh: 'Bot 回复与定时唤醒产出的图表和文档直接送达微信、飞书与 QQ，修复 QQ 唤醒主动推送。',
            en: 'Automatically sends generated images and documents to WeChat, Feishu and QQ, including Bot wake pushes on QQ.',
          },
        },
        {
          title: { zh: '主流本地 CLI 适配器升级', en: 'Updated local CLI adapters' },
          desc: {
            zh: '同步适配 Claude Code、Codex、Pi、Antigravity 与 DSH 0.3，支持安装取消与并发更新。',
            en: 'Refreshed Claude Code, Codex, Pi, Antigravity and DSH 0.3 support with cancellable installs and parallel npm updates.',
          },
        },
        {
          title: { zh: '全权设备分层权限边界', en: 'Tiered remote command trust' },
          desc: {
            zh: '经强密钥配对的全权设备完整开放项目路径、MCP、Hooks 与自动化配置，弱会话严守安全红线。',
            en: 'Full DPoP devices unlock project paths, MCP, Hooks and host automation settings while keeping LAN cookies locked down.',
          },
        },
      ],
      visual: { kind: 'custom', render: (lang) => <CliAndImScene lang={lang} /> },
      primaryCta: { label: { zh: '开始使用', en: 'Get Started' }, action: { kind: 'dismiss' } },
    },
  ],
}
