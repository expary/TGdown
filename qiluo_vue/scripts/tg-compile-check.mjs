import { readdirSync } from 'node:fs'
import { dirname, isAbsolute, normalize, relative, resolve, sep } from 'node:path'
import { fileURLToPath } from 'node:url'
import { build } from 'vite'
import vue from '@vitejs/plugin-vue'
import vueJsx from '@vitejs/plugin-vue-jsx'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const tgViews = resolve(root, 'src/views/Tg')
const tgApiNames = ['tgaccount', 'tgappconfig', 'tgbotchat', 'tgdownload', 'tglogin', 'tgproxy', 'tglocal']
const tgApis = tgApiNames.map((name) => resolve(root, 'src/api', name))
const files = (directory) =>
  readdirSync(directory, { withFileTypes: true }).flatMap((entry) =>
    entry.isDirectory() ? files(resolve(directory, entry.name)) : [resolve(directory, entry.name)]
  )
const views = files(tgViews).filter((path) => path.endsWith('.vue'))
const entries = [...views, ...tgApis.map((directory) => resolve(directory, 'index.ts'))]
const isTgModule = (path) => {
  const clean = normalize(path.split('?')[0])
  return [tgViews, ...tgApis].some(
    (directory) => clean === directory || clean.startsWith(directory + sep)
  )
}
const external = (id, importer) => {
  if (id.startsWith('\0')) return false
  if (id.startsWith('@/')) return !isTgModule(resolve(root, 'src', id.slice(2)))
  if (isAbsolute(id)) return !isTgModule(id)
  if (id.startsWith('.')) {
    return importer ? !isTgModule(resolve(dirname(importer.split('?')[0]), id)) : false
  }
  return true
}

await build({
  configFile: false,
  root,
  plugins: [vue(), vueJsx()],
  resolve: { alias: { '@': resolve(root, 'src') } },
  css: {
    preprocessorOptions: {
      less: {
        additionalData: '@import "' + resolve(root, 'src/styles/variables.module.less') + '";',
        javascriptEnabled: true
      }
    }
  },
  build: {
    outDir: process.env.TG_AUDIT_OUT_DIR || resolve(root, 'data/tg-compile-check'),
    emptyOutDir: true,
    minify: false,
    cssMinify: false,
    sourcemap: false,
    reportCompressedSize: false,
    lib: {
      entry: Object.fromEntries(
        entries.map((path) => [
          relative(resolve(root, 'src'), path).replace(/\.(vue|ts)$/, ''),
          path
        ])
      ),
      formats: ['es']
    },
    rollupOptions: { external }
  }
})
console.log(
  JSON.stringify({
    vueFiles: views.length,
    apiModules: tgApis.length,
    sharedDependenciesExternal: true,
    productionBundle: false
  })
)
