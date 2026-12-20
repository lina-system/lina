declare const __APP_VERSION__: string;
declare const __APP_COMMIT__: string;
declare const __LINA_WORK_ONLY__: boolean;

interface ImportMetaEnv {
  readonly VITE_LINA_SOURCE?: string;

  readonly VITE_LINA_MODE?: string;
}
