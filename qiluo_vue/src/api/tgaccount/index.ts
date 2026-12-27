import request from '@/axios'

export enum TgAccountApi {
  List = '/tg/account/list',
  Add = '/tg/account/add',
  Edit = '/tg/account/edit',
  Del = '/tg/account/del',
  Check = '/tg/account/check',
  RefreshStatus = '/tg/account/refresh_status'
}

export type AccountType = 'tg' | 'bot'

export interface TgAccountType {
  id: string
  account_type: AccountType
  name: string
  display_name?: string | null
  local_name?: string | null
  api_id: number
  api_hash: string
  bot_token: string
  phone: string
  session_path: string
  status: string
  remark?: string
  last_login_at?: string
  created_at?: string
  updated_at?: string
}

/** 新增/编辑时提交的字段（个人账号与机器人共用，按 account_type 区分） */
export interface TgAccountPayload {
  id?: string
  account_type: AccountType
  name: string
  api_id?: number
  api_hash?: string
  bot_token?: string
  phone?: string
  status?: string
  remark?: string
}

export interface TgAccountSearchParams {
  page_num?: number
  page_size?: number
  account_type?: string
  name?: string
  status?: string
}

export const GetTgAccountList = (
  params: TgAccountSearchParams
): Promise<IResponse<{ list: TgAccountType[]; total: number }>> => {
  return request.get({ url: TgAccountApi.List, params })
}

export const AddTgAccount = (data: Partial<TgAccountType>): Promise<IResponse<string>> => {
  return request.post({ url: TgAccountApi.Add, data })
}

export const EditTgAccount = (
  data: Partial<TgAccountType> & { id: string }
): Promise<IResponse<string>> => {
  return request.put({ url: TgAccountApi.Edit, data })
}

export const DelTgAccount = (params: { id: string }): Promise<IResponse<string>> => {
  return request.delete({ url: TgAccountApi.Del, params })
}

/** 检测单个账号状态（系统自动调用 Telegram 校验，非手动设置） */
export const CheckTgAccount = (params: { id: string }): Promise<IResponse<AccountCheckResult>> => {
  return request.get({ url: TgAccountApi.Check, params })
}

/** 批量刷新所有账号状态 */
export const RefreshTgAccountStatus = (): Promise<IResponse<AccountRefreshResult>> => {
  return request.post({ url: TgAccountApi.RefreshStatus })
}

export interface AccountCheckResult {
  /** 0=正常 1=异常 */
  status: string
  message: string
}

export interface AccountRefreshResult {
  ok: number
  bad: number
  message: string
}
