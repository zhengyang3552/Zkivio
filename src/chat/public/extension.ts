/** Supported embedded-chat surface for first-party, bundled extensions. */
export { AttachmentPresentationContext } from '../attachmentPresentation'
export { ChatMarkdown } from '../ChatMarkdown'
export { MessageList, type MessageListProps } from '../MessageList'
export { InputBar, type InputBarProps } from '../InputBar'
export { insertTextIntoComposer } from '../composerInsert'
import { draftKey, migrateComposerDraft as migrateDraft } from '../composerDraft'
export { draftKey, beginComposerAttachmentOperation, updateComposerDraft } from '../composerDraft'
export function migrateComposerDraft(fromId: string, toId: string) {
  return migrateDraft(draftKey(fromId), draftKey(toId))
}
export { KivioBlob } from '../KivioBlob'
export { DockContextMenu, type DockMenuAnchor, type DockMenuItem } from '../dock/DockContextMenu'
export { chatApi } from '../api'
export type { Conversation, PendingAttachment } from '../types'
