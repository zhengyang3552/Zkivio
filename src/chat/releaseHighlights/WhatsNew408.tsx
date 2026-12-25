import type { ReleaseHighlightEntry } from './catalog'
import { Devices, Teammates, Channels, Plugins, Coding } from './Scenes408'

export const whatsNew408: ReleaseHighlightEntry = {
  id: 'release-4.0.8-multidevice',
  version: '4.0.8',
  slides: [
    {
      eyebrow: { zh: 'v4.0.8 · 多设备 · Kivio Link', en: 'v4.0.8 · Multiple devices · Kivio Link' },
      title: { zh: '换台设备，接着工作', en: 'Pick up work on any device' },
      paragraphs: [{
        zh: '项目留在办公室的电脑上。回家打开笔记本接着改，出门用手机浏览器看进度。',
        en: 'Leave the code on your office computer. Edit it from a laptop at home or check progress in your phone browser.',
      }],
      features: [
        {
          title: { zh: '登录同一账号，连接多台电脑', en: 'Link your computers' },
          desc: { zh: '在项目所在的电脑上，进入「设置 → 远程访问」，开启「允许远程访问本机」。', en: 'Sign in with Google or GitHub under Settings → Remote access and enable access.' },
        },
        {
          title: { zh: '选项目就能开工', en: 'Open a project to start' },
          desc: { zh: '所有设备的项目、Bot 和对话都在同一侧栏。鼠标移到设备图标上，就能看到设备名。', en: 'Projects, Bots and chats share one sidebar. Hover over a device icon to see its name.' },
        },
        {
          title: { zh: '文件和命令留在原设备', en: 'Work stays on its host' },
          desc: { zh: '在笔记本上查看 Git 差异、修改文件、运行测试，都由办公室的电脑执行。', en: 'Edit files, review Git diffs and run commands on the computer that owns the project.' },
        },
      ],
      visual: { kind: 'custom', render: lang => <Devices lang={lang} /> },
      secondaryLabel: { zh: '跳过', en: 'Skip' },
    },
    {
      eyebrow: { zh: '数字员工 · Bots', en: 'Digital teammates · Bots' },
      title: { zh: '给每个 Bot 配好专长', en: 'Give each Bot a specialty' },
      paragraphs: [{
        zh: '让研究助理查内部资料，按你的模板写好周报，再交给另一台电脑上的 Bot 复核。',
        en: 'Let a research Bot read your notes, draft a brief from your template and pass it to a reviewer on another computer.',
      }],
      features: [
        {
          title: { zh: '专属知识库', en: 'Dedicated knowledge' },
          desc: { zh: '为 Bot 指定知识库，回答前自动查找相关资料。', en: 'Choose the collections each Bot can search for relevant context.' },
        },
        {
          title: { zh: '独立技能与权限', en: 'Skills and permissions' },
          desc: { zh: '把周报模板和写作步骤存成专属技能，再单独设置 Bot 的工具权限，减少重复确认。', en: 'Save routines in the Bot’s own skills folder and customize tool permissions to reduce repeat prompts.' },
        },
        {
          title: { zh: '跨设备交接，结果回到原话题', en: 'Handoffs across computers' },
          desc: { zh: '把任务交给另一台电脑上的 Bot，在「跨设备协作」里跟进。对方的回复会回到原对话。', en: 'Track work in Bot collaboration. Replies return to the conversation where you started.' },
        },
      ],
      visual: { kind: 'custom', render: lang => <Teammates lang={lang} /> },
    },
    {
      eyebrow: { zh: '消息渠道 · 13 种接入方式', en: 'Messaging · 13 integrations' },
      title: { zh: '在常用聊天软件里找 Bot', en: 'Chat with Bots anywhere' },
      paragraphs: [{
        zh: '在微信里问一句「昨天改了什么？」，电脑上的 Bot 查完项目，直接把结果发回来。',
        en: 'Ask what changed yesterday in WeChat. Your Bot checks the project and replies in the same chat.',
      }],
      features: [
        {
          title: { zh: '一个 Bot，多个渠道', en: 'One Bot, multiple channels' },
          desc: { zh: '在「设置 → 消息渠道」接入微信、飞书、QQ、Telegram、Slack 等。', en: 'Connect WeChat, Lark, QQ, Telegram, Slack and more in Settings → IM Channels.' },
        },
        {
          title: { zh: '私聊和群聊分开记', en: 'Keep conversations separate' },
          desc: { zh: '默认把私聊接到 Bot 主对话，每个群单独开话题，方便接着聊。', en: 'By default, direct messages go to the main chat and each group has its own topic.' },
        },
        {
          title: { zh: '任务有结果，主动发给你', en: 'Get updates in chat' },
          desc: { zh: '接收定时任务结果和待办提醒。支持的渠道还能收发文件、直接审批工具请求。', en: 'Receive scheduled results and reminders. Supported channels also handle files and approvals.' },
        },
      ],
      visual: { kind: 'custom', render: lang => <Channels lang={lang} /> },
    },
    {
      eyebrow: { zh: '插件市场 · Kivio', en: 'Kivio · Plugin marketplace' },
      title: { zh: '把插件装到指定设备', en: 'Choose where to install' },
      paragraphs: [{
        zh: '在官网找到 GitHub 插件，点「在 Kivio 中安装」打开详情，再选择安装设备。',
        en: 'Find GitHub on the website. Choose Install in Kivio to open its details, then pick a device.',
      }],
      features: [
        {
          title: { zh: '浏览公开插件市场', en: 'Explore the public catalog' },
          desc: { zh: '按开发、办公、设计等用途查找官方和社区插件。', en: 'Explore official and community plugins for coding, productivity and design.' },
        },
        {
          title: { zh: '安装前看清来源', en: 'Check before installing' },
          desc: { zh: '查看作者、版本和来源，了解插件的功能和配置要求。', en: 'Review the author, version, source and setup requirements.' },
        },
        {
          title: { zh: '按设备管理', en: 'Manage by device' },
          desc: { zh: '在插件市场选择目标设备，按需安装或更新。账号授权和插件数据留在那台设备上。', en: 'Install and update on the selected device. Account access and plugin data stay there.' },
        },
      ],
      visual: { kind: 'custom', render: lang => <Plugins lang={lang} /> },
    },
    {
      eyebrow: { zh: 'Agent 与对话', en: 'Agents and chat' },
      title: { zh: '追问细节，不打断主对话', en: 'Ask a side question' },
      paragraphs: [{
        zh: '选中回复里的一行代码，点「旁路提问」在侧栏追问。点「带回主对话」，就能把结论放进输入框。',
        en: 'Select code in a reply, choose Side Ask, then use Add to chat to bring the answer back to your draft.',
      }],
      features: [
        {
          title: { zh: 'Kivio Agent 可以独立改代码', en: 'Standalone coding tools' },
          desc: { zh: '开发者通过 SDK 就能搜索代码、修改文件、查看差异、执行命令，无需启动桌面端。', en: 'Use the SDK to search, edit, diff and run code without opening the desktop app.' },
        },
        {
          title: { zh: '发给外部 CLI 的消息可以重试', en: 'Retry a failed CLI turn' },
          desc: { zh: '发送失败时点「重试」，继续会话时自动补发遗漏的消息，不用重新输入。', en: 'Retry a failed send. Kivio forwards missed messages when you resume the session.' },
        },
        {
          title: { zh: '长对话先显示眼前的内容', en: 'Smoother long chats' },
          desc: { zh: '滚动到附近才加载代码高亮、公式和预览。表格还在生成时，也能保留横向滚动的位置。', en: 'Code, math and previews load as you scroll. Tables keep their scroll position as new rows arrive.' },
        },
      ],
      visual: { kind: 'custom', render: lang => <Coding lang={lang} /> },
      primaryCta: { label: { zh: '连接设备', en: 'Link devices' }, action: { kind: 'settings', tab: 'remote' } },
      secondaryLabel: { zh: '完成', en: 'Done' },
    },
  ],
}
