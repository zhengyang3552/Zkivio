// 设置导航的自定义线性图标。接口对齐 lucide-react（size / strokeWidth / className），
// 可直接替换 <Icon size={17} strokeWidth={1.75} />。fill=none + stroke=currentColor，
// 颜色随上层文字色（选中态 / 深色模式自动跟随）。

import './NavIcons.css'

interface IconProps {
  size?: number
  strokeWidth?: number
  className?: string
  'data-tool-icon'?: string
}

function svgProps({ size = 24, strokeWidth = 2, className, 'data-tool-icon': dataToolIcon }: IconProps) {
  return {
    width: size,
    height: size,
    viewBox: '0 0 24 24',
    fill: 'none',
    stroke: 'currentColor',
    strokeWidth,
    strokeLinecap: 'round' as const,
    strokeLinejoin: 'round' as const,
    'aria-hidden': true as const,
    'data-tool-icon': dataToolIcon,
    className,
  }
}

// 知识库：摊开的书；悬停时右页沿书脊翻到左侧
export function KnowledgeIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <path d="M12 6.5 C10 5 7 4.5 3.5 5 V18.5 C7 18 10 18.5 12 20 Z" />
      <path d="M12 6.5 C14 5 17 4.5 20.5 5 V18.5 C17 18 14 18.5 12 20 Z" />
      <path data-nav-motion="knowledge" d="M12 6.5 C14 5 17 4.5 20.5 5 V18.5 C17 18 14 18.5 12 20 Z" />
    </svg>
  )
}

// Kivio Study：学士帽，以学习语义区别于知识库的书本。
export function StudyIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <path d="M2.5 8.5 12 4l9.5 4.5L12 13 2.5 8.5Z" />
      <path d="M6 10.25v5.5c3.5 3 8.5 3 12 0v-5.5" />
      <path d="M21.5 8.5v7" />
    </svg>
  )
}

// 快速翻译：闪电
export function ScreenshotIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)}>
      <path d="M13 2 L4 14 H11 L11 22 L20 10 H13 Z" />
    </svg>
  )
}

// Lens：圆角取景框 + 镜头 + 对焦点
export function LensIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)}>
      <path d="M3.5 8.5 V6.5 A3 3 0 0 1 6.5 3.5 H8.5" />
      <path d="M15.5 3.5 H17.5 A3 3 0 0 1 20.5 6.5 V8.5" />
      <path d="M20.5 15.5 V17.5 A3 3 0 0 1 17.5 20.5 H15.5" />
      <path d="M8.5 20.5 H6.5 A3 3 0 0 1 3.5 17.5 V15.5" />
      <circle cx="12" cy="12" r="3.75" />
      <circle cx="12" cy="12" r="0.9" fill="currentColor" stroke="none" />
    </svg>
  )
}


// 使用原标志的透明轮廓，裁掉图像自带的留白，颜色跟随导航项。
export function KivioMarkIcon({ size = 24 }: IconProps) {
  return <i aria-hidden="true" className="kv-nav-logo-mark" style={{ width: size, height: size }} />
}

// 记忆：三层叠片（L1 注入 / L2 按需），顶层带标记点
export function MemoryIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)}>
      <path d="M12 3.5 L20.5 8 L12 12.5 L3.5 8 Z" />
      <path d="M3.5 12 L12 16.5 L20.5 12" />
      <path d="M3.5 16 L12 20.5 L20.5 16" />
      <circle cx="12" cy="8" r="1" fill="currentColor" stroke="none" />
    </svg>
  )
}


// 混音器：三条推子轨道，胶囊形推钮断开轨道
export function MixerIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)}>
      <path d="M6 3.5 V8 M6 12 V20.5" />
      <path d="M12 3.5 V12.5 M12 16.5 V20.5" />
      <path d="M18 3.5 V6 M18 10 V20.5" />
      <rect x="3.75" y="8" width="4.5" height="4" rx="1.5" />
      <rect x="9.75" y="12.5" width="4.5" height="4" rx="1.5" />
      <rect x="15.75" y="6" width="4.5" height="4" rx="1.5" />
    </svg>
  )
}


// 本地 CLI：终端窗口（标题栏 + 提示符 + 光标）
export function CliIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)}>
      <rect x="3" y="4" width="18" height="16" rx="3" />
      <path d="M3 8 H21" />
      <path d="M7 12 L9.5 14 L7 16" />
      <path d="M12 16 H16" />
    </svg>
  )
}


// 助手：圆角机器人头（天线 + 双眼）；悬停眨眼
export function AgentIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <rect x="4" y="7.5" width="16" height="12.5" rx="5" />
      <path d="M12 7.5 V5" />
      <circle cx="12" cy="3.75" r="1.25" fill="currentColor" stroke="none" />
      <path data-nav-motion="agent" d="M9.5 12 V14.5 M14.5 12 V14.5" />
    </svg>
  )
}

// MCP：插头/连接
export function McpIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)}>
      <path d="M9 3 V7" />
      <path d="M15 3 V7" />
      <path d="M7 7 H17 V11 A5 5 0 0 1 7 11 Z" />
      <path d="M12 16 V21" />
    </svg>
  )
}

// 对话库：前景气泡带尾巴，后面一枚气泡露出右上角
export function SessionsIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)}>
      <path d="M8.5 6 V5.5 A2 2 0 0 1 10.5 3.5 H18.5 A2 2 0 0 1 20.5 5.5 V11.5 A2 2 0 0 1 18.5 13.5 H18.5" />
      <path d="M5.5 8 H14.5 A2 2 0 0 1 16.5 10 V15.5 A2 2 0 0 1 14.5 17.5 H9.5 L6 20.5 V17.5 H5.5 A2 2 0 0 1 3.5 15.5 V10 A2 2 0 0 1 5.5 8 Z" />
      <path d="M7 12.75 H13" />
    </svg>
  )
}


// 插件：底座右上切出一道大弧，弧外嵌一枚四分之一圆模块；悬停时不位移，模块由空心变实心，表示「已接入」
export function PluginIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <path d="M12.5 3.5 H6.5 A3 3 0 0 0 3.5 6.5 V17.5 A3 3 0 0 0 6.5 20.5 H17.5 A3 3 0 0 0 20.5 17.5 V11.5 A8 8 0 0 1 12.5 3.5 Z" />
      <path data-nav-motion="plugin" d="M15 3.5 H18 A2.5 2.5 0 0 1 20.5 6 V9 A5.5 5.5 0 0 1 15 3.5 Z" fill="currentColor" fillOpacity={0} />
    </svg>
  )
}

// 新建聊天：缺一角的对话气泡 + 加号；悬停加号转一刻
export function ComposeIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <path d="M12 4 A8 8 0 0 0 5.1 16 L4 20 L8 18.9 A8 8 0 0 0 20 12" />
      <path data-nav-motion="compose" d="M18 3.5 V8.5 M15.5 6 H20.5" />
    </svg>
  )
}

export function SearchNavIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <g data-nav-motion="search">
        <circle cx="10.5" cy="10.5" r="6.5" />
        <path d="M7.5 9.5 A3.2 3.2 0 0 1 9.5 7.5" />
        <path d="m15.2 15.2 4.8 4.8" />
      </g>
    </svg>
  )
}

export function AutomationIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <circle cx="12" cy="12" r="8.5" />
      <path d="M12 12 H16" />
      <path data-nav-motion="automation" d="M12 12 V6.5" />
    </svg>
  )
}

export function ScheduleIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <circle cx="12" cy="12" r="8.5" />
      <path d="M12 6.5 V12 L16 14.5" />
    </svg>
  )
}

// 任务：开口圆环 + 破框对勾；悬停顺滑重绘对勾
export function TasksIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <path d="M15.85 4.7 A8.25 8.25 0 1 0 20.2 11.15" />
      <path data-nav-motion="tasks" pathLength={1} d="M8.75 11.75 L11.5 14.5 L20 6" />
    </svg>
  )
}

// 扩展：三块方格 + 一枚菱形；悬停菱形转四分之一圈
export function ExtensionsIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <rect x="3.5" y="3.5" width="7" height="7" rx="2" />
      <rect x="3.5" y="13.5" width="7" height="7" rx="2" />
      <rect x="13.5" y="13.5" width="7" height="7" rx="2" />
      <path data-nav-motion="extensions" d="M17 2.75 L21.25 7 L17 11.25 L12.75 7 Z" />
    </svg>
  )
}

// Skill：卷轴
export function SkillIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)}>
      <path d="M15 8 H10" />
      <path d="M15 12 H10" />
      <path d="M19 17 V5 A2 2 0 0 0 17 3 H4" />
      <path d="M8 21 H20 A2 2 0 0 0 22 19 V18 A1 1 0 0 0 21 17 H11 A1 1 0 0 0 10 18 V19 A2 2 0 1 1 6 19 V5 A2 2 0 1 0 2 5 V7 A1 1 0 0 0 3 8 H6" />
    </svg>
  )
}

// 插件 / Skill 没有自带图标时的占位图标（插件市场、Skill 卡片）。不复用导航图标，避免列表看起来像菜单入口。
// 插件：一块乐高积木（顶面两颗凸点）
export function DefaultPluginIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <path d="M6 8.5 V6.5 A1 1 0 0 1 7 5.5 H9 A1 1 0 0 1 10 6.5 V8.5" />
      <path d="M14 8.5 V6.5 A1 1 0 0 1 15 5.5 H17 A1 1 0 0 1 18 6.5 V8.5" />
      <rect x="3.5" y="8.5" width="17" height="10" rx="1.75" />
    </svg>
  )
}

// Skill：斜杠指令 / + 顺斜率排布的规则线（无套框，贴合斜杠调用与结构化技能语义）
export function DefaultSkillIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <path d="M9.25 5 L5 19" />
      <path d="M12.5 7.5 H19.25" />
      <path d="M11.15 12 H19.25" />
      <path d="M9.8 16.5 H16.5" />
    </svg>
  )
}

// 网络搜索：地球仪（经线椭圆 + 弯曲纬线），填满 viewBox，小尺寸也清晰
export function WebSearchIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)}>
      <circle cx="12" cy="12" r="8.75" />
      <path d="M12 3.25 a 4 8.75 0 0 0 0 17.5 a 4 8.75 0 0 0 0 -17.5" />
      <path d="M4.2 8.5 Q12 10.6 19.8 8.5" />
      <path d="M4.2 15.5 Q12 13.4 19.8 15.5" />
    </svg>
  )
}


// 电脑操控：显示器里一枚指针
export function ComputerIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)}>
      <rect x="2" y="3" width="20" height="14" rx="3" />
      <path d="M8 21h8m-4-4v4" />
      <path d="M9 6.75l6.75 2.5-3.25 1.25-1.25 3.25Z" />
    </svg>
  )
}

// 媒体站：带播放键的画面 + 生成星芒；悬停星芒闪转
export function MediaIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <path d="M13 6 H6.5 A3 3 0 0 0 3.5 9 V17.5 A3 3 0 0 0 6.5 20.5 H15.5 A3 3 0 0 0 18.5 17.5 V10.5" />
      <path d="M9.5 10.75 V15.75 L13.5 13.25 Z" />
      <path data-nav-motion="media" d="M18.5 2.5 C18.8 4.2 19.3 4.7 21 5 C19.3 5.3 18.8 5.8 18.5 7.5 C18.2 5.8 17.7 5.3 16 5 C17.7 4.7 18.2 4.2 18.5 2.5 Z" />
    </svg>
  )
}

// 笔记：折角便签 + 两行字；悬停逐行书写
export function NotesIcon(props: IconProps) {
  return (
    <svg {...svgProps(props)} aria-hidden="true">
      <path d="M14.5 20.5 H7 A3 3 0 0 1 4 17.5 V6.5 A3 3 0 0 1 7 3.5 H17 A3 3 0 0 1 20 6.5 V15 Z" />
      <path d="M14.5 20.5 V17 A2 2 0 0 1 16.5 15 H20" />
      <path data-nav-motion="notes-a" pathLength={1} d="M8 8.5 H16" />
      <path data-nav-motion="notes-b" pathLength={1} d="M8 12 H12.5" />
    </svg>
  )
}
