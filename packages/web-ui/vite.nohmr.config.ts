import {defineConfig, mergeConfig} from 'vite';

import baseConfig from './vite.config';

// Used by `make dev`: without HMR, an edit does not reload the window and wipe its state.
export default mergeConfig(baseConfig, defineConfig({server: {hmr: false}}));
