import { memo, useLayoutEffect, type ContextType, type ReactNode } from 'react'
import { LangContext } from '../components/i18n'
import { ChatSidebarPane, type ChatSidebarPaneProps } from './ChatSidebarPane'
import { ChatDockTabContext } from './dock/dockPreview'

export interface WindowPanels {
  sidebar: ReactNode
  drawerOpen: boolean
}

export interface ChatSidebarBindingProps extends ChatSidebarPaneProps {
  setPanels: (panels: WindowPanels) => void
  hidden: boolean
  drawerOpen: boolean
  showTab: ContextType<typeof ChatDockTabContext>
}

// Keep the sidebar mounted in the window. Only republish when its inputs
// change, so streaming updates in the editor do not rerender the window.
export const ChatSidebarBinding = memo(function ChatSidebarBinding({
  setPanels,
  hidden,
  drawerOpen,
  showTab,
  ...props
}: ChatSidebarBindingProps) {
  useLayoutEffect(() => {
    setPanels({
      drawerOpen,
      sidebar: hidden ? null : (
        <LangContext.Provider value={props.lang}>
          <ChatDockTabContext.Provider value={showTab}>
            <ChatSidebarPane {...props} />
          </ChatDockTabContext.Provider>
        </LangContext.Provider>
      ),
    })
  })
  return null
})
