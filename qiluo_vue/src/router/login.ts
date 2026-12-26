// Vue Router already decodes the query value. Keep nested query strings and anchors intact.
export const loginRedirect = (value: unknown): string | undefined => {
  if (typeof value !== 'string' || !value.startsWith('/') || /^\/[\\/]/.test(value)) return
  if (value.split(/[?#]/, 1)[0] === '/login') return
  return value
}

export const loginLocation = (fullPath: string) => ({
  path: '/login',
  query: { redirect: loginRedirect(fullPath) },
  replace: true
})
