import request from '@/axios'

export interface VaultDashApiProfile {
  id: string
  name: string
  url: string
  warehouse_id: number
  upload_key: string
  auto_share: boolean
  auto_publish: boolean
  categories: string[]
  target_ids: string[]
  main_photo_count: number
}
export type VaultDashApiPayload = Omit<VaultDashApiProfile, 'id'> & { id?: string }
export type VaultDashApiOption = Pick<VaultDashApiProfile, 'id' | 'name' | 'warehouse_id'>

export const getVaultDashApis = (): Promise<IResponse<{ list: VaultDashApiProfile[] }>> =>
  request.get({ url: '/tg/local_tools/vaultdash/list' })
export const getVaultDashApiOptions = (): Promise<IResponse<{ list: VaultDashApiOption[] }>> =>
  request.get({ url: '/tg/download/vaultdash_apis' })
export const saveVaultDashApi = (
  data: VaultDashApiPayload
): Promise<IResponse<VaultDashApiProfile>> =>
  request.post({ url: '/tg/local_tools/vaultdash/save', data })
export const deleteVaultDashApi = (id: string): Promise<IResponse<string>> =>
  request.delete({ url: '/tg/local_tools/vaultdash/delete', params: { id } })
