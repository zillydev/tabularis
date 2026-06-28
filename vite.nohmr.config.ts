import { mergeConfig, defineConfig } from 'vite'
import baseConfig from './vite.config'

// Dev config with Hot Module Replacement disabled. Editing source then will not
// auto-reload the running app — so the window keeps its in-memory UI state
// (open connections, loaded table data) until you manually refresh. The port is
// supplied on the CLI via `--port`. Used by `make dev-no-reload`.
export default mergeConfig(
  baseConfig,
  defineConfig({
    server: {
      hmr: false,
    },
  }),
)
