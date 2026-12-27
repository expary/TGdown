import type { AccountType, TgAccountType } from '@/api/tgaccount'

// Apply after pagination so skipped accounts never hide a later page.
export const selectableAccount = (row: TgAccountType, kind: AccountType) =>
  (!row.account_type || row.account_type === kind) &&
  (row.status == null || row.status === '0') &&
  (kind === 'bot' || row.session_path == null || !!row.session_path.trim())

export const accountTitle = (row: TgAccountType) =>
  row.display_name?.trim() ||
  (row.name && !/^新TG账号\s*\d+$/.test(row.name) ? row.name : 'TG 账号 · ' + row.id.slice(-6))

// Account and bot-chat endpoints expose bounded pages. Count every fetched row
// before filtering out private chats and ignore pages from a superseded dialog.
export async function selectionPages<T>(
  fetchPage: (
    page: number
  ) => Promise<{ data: { list: T[]; total?: number; total_pages?: number } }>,
  key: (row: T) => string,
  current: () => boolean
): Promise<T[] | undefined> {
  const rows = new Map<string, T>()
  let read = 0
  for (let page = 1; current(); page++) {
    const { data } = await fetchPage(page)
    if (!current()) return
    const batch = data.list ?? []
    for (const row of batch) rows.set(key(row), row)
    read += batch.length
    if (
      !batch.length ||
      (data.total_pages != null ? page >= data.total_pages : read >= (data.total ?? read))
    ) {
      return Array.from(rows.values())
    }
  }
}
