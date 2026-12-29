import request from '@/axios'

export type LocalTool = 'bot_api' | 'ffmpeg'
export type ToolAction = 'install_bot_api' | 'install_ffmpeg' | 'start_bot_api' | 'stop_bot_api'

interface LocalPackage {
  version: string
  size: number
  provider: string
  url: string
  sha256: string
  compat_x64: boolean
}

export interface ComponentStatus {
  version: string | null
  probe_version: string | null
  managed: boolean
  can_install: boolean
  package: LocalPackage | null
}

export interface LocalStatus {
  os: string
  arch: string
  bot_api: ComponentStatus
  ffmpeg: ComponentStatus
  bot_state: 'running' | 'stopped' | 'occupied'
  bot_url: string
  job: {
    tool: LocalTool
    busy: boolean
    log: string[]
    received: number
    total: number
    error: string | null
  } | null
}

export const getLocalStatus = (): Promise<IResponse<LocalStatus>> =>
  request.get({ url: '/tg/local_tools/status', timeout: 16000 })

export const runToolAction = (action: ToolAction): Promise<IResponse<string>> =>
  request.post({ url: '/tg/local_tools/action', data: { action } })
