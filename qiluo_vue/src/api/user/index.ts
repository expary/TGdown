import request from '@/axios'

export const PutResetPassword = (data: { old_password: string; new_password: string }) =>
  request.put({ url: '/sys/user/reset_password', data })

export const PutUpdateAvatar = (data: { avatar: string }): Promise<IResponse<string>> =>
  request.put({ url: '/sys/user/update_avatar', data })

export const PutRefershToken = (): Promise<IResponse<any>> =>
  request.put({ url: '/sys/user/refersh_token' })

export const GetLoginOut = () => request.get({ url: '/sys/user/login_out' })
