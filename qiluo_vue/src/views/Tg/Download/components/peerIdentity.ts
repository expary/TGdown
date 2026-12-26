import type { TgAccountType } from '@/api/tgaccount'
import type { TgChatItem } from '@/api/tglogin'
import { GetTgProfile } from '@/api/tglogin'
import type { TgBotChatType } from '@/api/tgbotchat'
import { GetTgBotProfile, GetTgBotChatAvatar } from '@/api/tgbotchat'

type AccountPeer = Pick<
  TgAccountType,
  'id' | 'name' | 'display_name' | 'account_type' | 'status' | 'last_login_at'
> & {
  session_path?: string
  hasLogin?: boolean
}
export type Peer = AccountPeer | TgChatItem | TgBotChatType
type Details = { name?: string; username?: string; avatar?: string | null }

export function peerValue(peer: Peer) {
  if ('peer_id' in peer) return peer.peer_id + ':' + peer.chat_type
  if ('chat_id' in peer) return peer.chat_id
  return peer.id
}

export function peerIdentity(peer: Peer, details?: Details) {
  if ('chat_type' in peer) {
    const username = peer.username ? '@' + peer.username.replace(/^@/, '') : ''
    return {
      name: peer.title || username || '未命名',
      alias: peer.title ? username : '',
      avatar: peer.avatar_data_url || details?.avatar,
      tag: ''
    }
  }
  const bot = peer.account_type === 'bot'
  const alias = /^新TG账号\s*\d+$/.test(peer.name) ? '' : peer.name
  const handle = details?.username ? '@' + details.username.replace(/^@/, '') : ''
  const name = details?.name || peer.display_name || alias || '账号 ' + peer.id.slice(-4)
  return {
    name,
    alias: [handle, alias]
      .filter((item, i, all) => item && item !== name && all.indexOf(item) === i)
      .join(' · '),
    avatar: details?.avatar,
    tag: bot ? 'BOT' : 'TG'
  }
}

// The selected value and both dropdowns share the same account objects. A new
// account list starts a fresh cache without retaining profile data across logins.
const requests = new WeakMap<Peer, Promise<Details>>()
async function fetchDetails(peer: Peer): Promise<Details> {
  if ('chat_id' in peer) {
    const { data } = await GetTgBotChatAvatar({ bot_id: peer.bot_id, chat_id: peer.chat_id })
    return { avatar: data }
  }
  if ('peer_id' in peer) return {}
  if (peer.status !== '0') return {}
  const bot = peer.account_type === 'bot'
  if (!bot && !(peer.session_path || peer.last_login_at || peer.hasLogin)) return {}
  const { data } = bot ? await GetTgBotProfile(peer.id) : await GetTgProfile({ id: peer.id })
  // Old servers only return the bot's avatar data URL.
  if (typeof data === 'string') return { avatar: data }
  return { name: data?.display_name, username: data?.username, avatar: data?.avatar_data_url }
}

export function peerDetails(peer: Peer) {
  const pending = requests.get(peer)
  if (pending) return pending
  const request = fetchDetails(peer).catch(() => {
    requests.delete(peer)
    return {}
  })
  requests.set(peer, request)
  return request
}
