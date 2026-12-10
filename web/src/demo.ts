import { useChatConfig } from './chatConfig'

/**
 * Demo mode, as reported by the chat server in `GET /chat/config`. In the demo
 * the server fetches no link preview, searches no GIF and hands out no
 * STUN/TURN server, so the interface offers none of them.
 */
export function useChatDemo(): boolean {
  return useChatConfig().demo === true
}
