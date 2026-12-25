import { useEffect, useRef, type CSSProperties, type PointerEvent } from 'react'
import { Check, MessageSquare, TerminalSquare } from 'lucide-react'
import type { I18n } from '../../components/i18n'
import { AgentIcon } from '../../components/AgentIcon'
import { KivioBlob } from '../../chat/public/mascot'

type WelcomeStepProps = {
  t: I18n
}

const CLI_AGENTS = [
  { id: 'claude', name: 'Claude Code' },
  { id: 'codex', name: 'Codex' },
  { id: 'gemini', name: 'Gemini CLI' },
  { id: 'opencode', name: 'OpenCode' },
  { id: 'kimi', name: 'Kimi CLI' },
  { id: 'grok', name: 'Grok CLI' },
]

const order = (i: number) => ({ '--i': i } as CSSProperties)

/**
 * 序章：左侧是墨墨与主张，右侧是两张会动的「产品切片」——内置 Agent 执行与本机外部编码 CLI，
 * 鼠标移动时按景深轻微视差。底部跑马灯列出其余能力。
 */
export function WelcomeStep({ t }: WelcomeStepProps) {
  const heroRef = useRef<HTMLDivElement>(null)
  const frameRef = useRef(0)
  useEffect(() => () => cancelAnimationFrame(frameRef.current), [])

  // 视差只写 CSS 变量，不进 React 状态；一帧最多写一次。
  const handlePointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const host = heroRef.current
    if (!host || frameRef.current) return
    const { clientX, clientY } = event
    frameRef.current = requestAnimationFrame(() => {
      frameRef.current = 0
      const rect = host.getBoundingClientRect()
      if (!rect.width || !rect.height) return
      host.style.setProperty('--mx', (((clientX - rect.left) / rect.width) * 2 - 1).toFixed(3))
      host.style.setProperty('--my', (((clientY - rect.top) / rect.height) * 2 - 1).toFixed(3))
    })
  }

  const ticker = t.onboardingWelcomeTicker.split(' · ')

  return (
    <div className="ob-hero" ref={heroRef} onPointerMove={handlePointerMove}>
      <section className="ob-hero-copy">
        <div className="ob-greet ob-in" style={order(0)}>
          <span className="ob-greet-blob"><KivioBlob size={52} mood="speak" /></span>
          <span className="ob-greet-bubble">{t.onboardingWelcomeGreeting}</span>
        </div>
        <h1 className="ob-hero-title">
          <span className="ob-hero-line ob-in" style={order(1)}>{t.onboardingWelcomeTitleLead}</span>
          <span className="ob-hero-line ob-hero-line--ink ob-in" style={order(2)}>{t.onboardingWelcomeTitleAccent}</span>
        </h1>
        <p className="ob-sub ob-hero-sub ob-in" style={order(3)}>{t.onboardingWelcomeSubtitle}</p>
        <ol className="ob-route ob-in" style={order(4)} aria-label={t.onboardingWelcomeRouteLabel}>
          {[t.onboardingStepAppearance, t.onboardingStepProvider, t.onboardingStepWebSearch, t.onboardingStepHotkey].map((label, index) => (
            <li key={label} style={order(index)}>
              <span className="ob-route-num">{String(index + 1).padStart(2, '0')}</span>
              <span>{label}</span>
            </li>
          ))}
        </ol>
        <p className="ob-hero-note ob-in" style={order(5)}>{t.onboardingWelcomeFootnote}</p>
      </section>

      <section className="ob-collage" aria-hidden>
        <div className="ob-depth ob-depth--agent" style={order(2)}>
          <div className="ob-vig ob-vig--agent">
            <header className="ob-vig-head"><MessageSquare size={13} />Kivio Agent</header>
            <div className="ob-agent-user">{t.onboardingWelcomeDemoPrompt}</div>
            <div className="ob-agent-act">
              <span className="ob-agent-spin" />
              <Check size={12} strokeWidth={2.6} className="ob-agent-check" />
              <span>{t.onboardingWelcomeDemoActivity}</span>
            </div>
            <div className="ob-agent-lines">
              <i /><i /><i />
            </div>
          </div>
        </div>

        <div className="ob-depth ob-depth--cli" style={order(3)}>
          <div className="ob-vig ob-vig--cli">
            <header className="ob-vig-head">
              <span className="ob-cli-dots"><i /><i /><i /></span>
              <TerminalSquare size={13} />~/projects
            </header>
            <div className="ob-cli-line">
              <span className="ob-cli-prompt">❯</span>
              <span className="ob-cli-roll">
                <span className="ob-cli-track">
                  {[...CLI_AGENTS, CLI_AGENTS[0]].map((agent, index) => (
                    <span key={`${agent.id}-${index}`} className="ob-cli-agent">
                      <AgentIcon id={agent.id} size={13} />
                      {agent.name}
                    </span>
                  ))}
                </span>
              </span>
            </div>
            <div className="ob-cli-note">{t.onboardingWelcomeDemoCli}</div>
          </div>
        </div>
      </section>

      <div className="ob-ticker ob-in" style={order(6)} aria-label={t.onboardingWelcomeTickerLabel}>
        <div className="ob-ticker-track">
          {[0, 1].map((copy) => (
            <ul key={copy} aria-hidden={copy === 1 ? true : undefined}>
              {ticker.map((item) => <li key={item}>{item}</li>)}
            </ul>
          ))}
        </div>
      </div>
    </div>
  )
}
