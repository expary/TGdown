import request from '@/axios'

export enum TgLoginApi {
  Do = '/tg/login/do',
  Groups = '/tg/login/groups',
  GroupAvatar = '/tg/login/groups/avatar',
  Profile = '/tg/login/profile'
}

export type LoginMethod = 'phone' | 'qr'

export interface TgLoginParams {
  id: string
  method: LoginMethod | 'password'
  phone?: string
  code?: string
  password?: string
  qr_token?: string
}

export interface TgLoginResult {
  /** need_code | need_password | need_qr | success */
  step: 'need_code' | 'need_password' | 'need_qr' | 'success'
  message: string
  qr_url?: string | null
  qr_token?: string | null
  expires_in?: number | null
  hint?: string | null
  username?: string | null
  user_id?: string | null
}

export interface TgChatItem {
  peer_id: string
  chat_type: string
  title: string
  username: string
  joined: boolean
  photo_id?: string | null
  avatar_data_url?: string | null
}

export interface TgProfile {
  username?: string
  display_name?: string
  phone?: string | null
  avatar_data_url: string | null
}

export const DoTgLogin = (data: TgLoginParams): Promise<IResponse<TgLoginResult>> => {
  // TG RPC 可能需要等待网络/代理恢复，使用比普通 API 更长的等待窗口。
  return request.post({ url: TgLoginApi.Do, data, timeout: 45000 })
}

export const GetTgGroups = async (params: {
  id: string
  refresh?: boolean
}): Promise<IResponse<TgChatItem[]>> => {
  let continuation: string | undefined
  for (;;) {
    const result: IResponse<TgChatItem[] | { continuation: string }> = await request.get({
      url: TgLoginApi.Groups,
      params: { ...params, paged: true, continuation },
      timeout: 30000
    })
    if (Array.isArray(result.data)) return { ...result, data: result.data }
    const next = result.data?.continuation
    if (!next || next === continuation) throw new Error('群组同步未完成，请重新刷新')
    continuation = next
  }
}

export const GetTgGroupAvatar = (params: {
  id: string
  peer_id: string
  chat_type: string
}): Promise<IResponse<string | null>> => {
  return request.get({ url: TgLoginApi.GroupAvatar, params, timeout: 15000 })
}

export const GetTgProfile = (params: { id: string }): Promise<IResponse<TgProfile>> => {
  return request.get({ url: TgLoginApi.Profile, params, timeout: 15000 })
}
