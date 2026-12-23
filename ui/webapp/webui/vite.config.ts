import { defineConfig, type Plugin } from 'vite'
import vue from '@vitejs/plugin-vue'
import tailwindcss from '@tailwindcss/vite'
import { fileURLToPath, URL } from 'node:url'
import fs from 'node:fs'
import path from 'node:path'
import { gzipSync } from 'node:zlib'

const GZIP_EXTS = new Set(['.js', '.css', '.html', '.svg', '.json'])

function gzipPrecompress(): Plugin {
  let outDir = 'dist'
  return {
    name: 'bk-gzip-precompress',
    apply: 'build',
    configResolved(cfg) {
      outDir = path.resolve(cfg.root, cfg.build.outDir)
    },
    closeBundle() {
      const walk = (dir: string) => {
        if (!fs.existsSync(dir)) return
        for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
          const full = path.join(dir, entry.name)
          if (entry.isDirectory()) {
            walk(full)
          } else if (entry.isFile() && GZIP_EXTS.has(path.extname(entry.name))) {
            const raw = fs.readFileSync(full)
            if (raw.length < 1024) continue
            const gz = gzipSync(raw, { level: 9 })
            if (gz.length < raw.length) {
              fs.writeFileSync(`${full}.gz`, gz)
            }
          }
        }
      }
      walk(outDir)
    },
  }
}

// Dev proxy targets the Blitzkrieg gateway (ui_kit_web) serving /api/* on the
// same host; no cross-origin in dev, none needed in prod (same origin).
export default defineConfig({
  base: '/panel/',
  plugins: [vue(), tailwindcss(), gzipPrecompress()],
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
    },
  },
  server: {
    port: 51889,
    proxy: {
      '/api': { target: 'http://127.0.0.1:51888', changeOrigin: false },
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    rollupOptions: {
      output: {
        /**
         * Keep the heavy vendor surfaces out of the entry chunk (#781). Pages
         * arrive through `defineAsyncComponent`, so a page chunk only drags in
         * the vendor chunk it actually imports: echarts + zrender for the
         * chart pages, Vue Flow for the blueprint canvas, the icon set for the
         * shell and every page. Vue/Pinia/VueUse form the shared runtime chunk
         * that the shell needs anyway. Anything unmatched stays with its
         * importing chunk (Rollup hoists deps shared by several chunks), so an
         * unlisted library can never silently reassemble into the entry.
         */
        manualChunks(id: string): string | undefined {
          if (!id.includes('node_modules')) return undefined
          // Last `node_modules/` segment: handles pnpm layouts and nested deps.
          const pkg = id.split('node_modules/').pop() ?? id
          if (pkg.startsWith('echarts/') || pkg.startsWith('zrender/')) return 'echarts'
          if (pkg.startsWith('@vue-flow/')) return 'vue-flow'
          if (pkg.startsWith('lucide-vue-next/')) return 'icons'
          if (
            pkg.startsWith('reka-ui/') ||
            pkg.startsWith('tailwind-merge/') ||
            pkg.startsWith('clsx/') ||
            pkg.startsWith('class-variance-authority/')
          ) {
            return 'ui-vendor'
          }
          if (
            pkg.startsWith('vue/') ||
            pkg.startsWith('@vue/') ||
            pkg.startsWith('pinia/') ||
            pkg.startsWith('@vueuse/') ||
            pkg.startsWith('vue-demi/')
          ) {
            return 'vue-vendor'
          }
          return undefined
        },
      },
    },
  },
})
