declare module 'virtual:arbuz-auto-i18n' {
  export function loadAutoDictionary(lang: string): Promise<Record<string, string> | undefined>;
}
