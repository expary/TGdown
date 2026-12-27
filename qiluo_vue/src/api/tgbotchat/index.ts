import request from '@/axios'

export enum TgBotChatApi {
  List = '/tg/bot_chat/list',
  Sync = '/tg/bot_chat/sync',
  Add = '/tg/bot_chat/add',
  Del = '/tg/bot_chat/del',
  Avatar = '/tg/bot_chat/avatar',
  ChatAvatar = '/tg/bot_chat/chat_avatar'
}

export type ChatType = 'private' | 'group' | 'supergroup' | 'channel'

export interface TgBotChatType {
  id: string
  bot_id: string
  chat_id: string
  chat_type: ChatType | string
  title: string
  username: string
  /** 0=普通成员 1=管理员 */
  is_admin: string
  admin_rights: string
  member_count: number
  membership?: 'member' | 'left' | 'unknown'
  permission_fresh?: number
  member_count_state?: 'fresh' | 'stale' | 'unknown'
  avatar_data_url?: string
  last_sync_at?: string | null
}

export interface TgBotChatSearchParams {
  page_num?: number
  page_size?: number
  bot_id?: string
  chat_type?: string
  title?: string
  is_admin?: string
}

export const GetTgBotChatList = (
  params: TgBotChatSearchParams
): Promise<IResponse<{ list: TgBotChatType[]; total: number }>> => {
  return request.get({ url: TgBotChatApi.List, params })
}

export const SyncTgBotChat = (data: { bot_id: string }): Promise<IResponse<string>> => {
  return request.post({ url: TgBotChatApi.Sync, data, timeout: 120000 })
}

export const AddTgBotChat = (data: {
  bot_id: string
  chat: string
}): Promise<IResponse<string>> => {
  return request.post({ url: TgBotChatApi.Add, data, timeout: 120000 })
}

export const DelTgBotChat = (params: { id: string }): Promise<IResponse<string>> => {
  return request.delete({ url: TgBotChatApi.Del, params })
}

export const GetTgBotAvatar = (params: { id: string }): Promise<IResponse<string | null>> => {
  return request.get({ url: TgBotChatApi.Avatar, params, timeout: 15000 })
}

export const GetTgBotProfile = (
  id: string
): Promise<IResponse<{ display_name: string; username: string; avatar_data_url: string | null }>> =>
  request.get({ url: TgBotChatApi.Avatar, params: { id, profile: true }, timeout: 15000 })

export const GetTgBotChatAvatar = (params: {
  bot_id: string
  chat_id: string
}): Promise<IResponse<string | null>> => {
  return request.get({ url: TgBotChatApi.ChatAvatar, params, timeout: 15000 })
}
