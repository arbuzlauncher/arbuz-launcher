declare module 'virtual:arbuz-i18n' {
  export function loadDictionary(lang: string): Promise<Record<string, string> | undefined>;
}
