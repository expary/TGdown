import request from '@/axios'

export const role_permission_list = (): Promise<IResponse<string[]>> =>
  request.get({ url: '/sys/roleapi/role_permission_list' })
