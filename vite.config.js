import { defineConfig } from 'vite';

export default defineConfig({
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ['**/src-tauri/**']
    }
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    minify: 'esbuild',
    rollupOptions: {
      output: {
        manualChunks: {
          codemirror: [
            '@codemirror/state',
            '@codemirror/view',
            '@codemirror/commands',
            '@codemirror/language',
            '@codemirror/search',
            '@codemirror/theme-one-dark'
          ],
          'codemirror-langs': [
            '@codemirror/lang-css',
            '@codemirror/lang-html',
            '@codemirror/lang-javascript',
            '@codemirror/lang-json',
            '@codemirror/lang-markdown',
            '@codemirror/lang-python',
            '@codemirror/lang-xml',
            '@codemirror/lang-yaml',
            '@codemirror/legacy-modes/mode/dockerfile',
            '@codemirror/legacy-modes/mode/properties',
            '@codemirror/legacy-modes/mode/shell',
            '@codemirror/legacy-modes/mode/toml'
          ],
          xterm: ['@xterm/xterm', '@xterm/addon-fit']
        }
      }
    }
  }
});
