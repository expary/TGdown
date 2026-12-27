import type { TgAccountType } from './index'

type Identity = Pick<TgAccountType, 'id'> &
  Partial<Pick<TgAccountType, 'name' | 'account_type' | 'display_name' | 'last_login_at'>>

// Older servers still send a temporary signup label. Filter it only in the
// local name field. A real Telegram profile can have any display name.
export function accountTitle(row: Identity, profile?: string | null) {
  const local = row.name?.trim()
  const suffix = String(row.id ?? '').slice(-6)
  if (row.account_type === 'bot') return local || profile?.trim() || '机器人 · ' + suffix
  const display = profile?.trim() || row.display_name?.trim()
  if (display) return display
  if (local && !/^新TG账号\s*\d+$/.test(local)) return local
  return (row.last_login_at ? 'TG 账号 · ' : '待登录 · ') + suffix
}
