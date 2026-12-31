import { readFileSync, statSync } from 'node:fs';
import { resolve } from 'node:path';
import ts from 'typescript';

const index = 'virtual:arbuz-i18n';
const dictionary = index + '/';

function readTables(filename) {
  const stat = statSync(filename, { bigint: true });
  const stamp = [stat.mtimeNs, stat.ctimeNs, stat.size].join(':');
  return { stamp, read: () => {
    const source = ts.createSourceFile(filename, readFileSync(filename, 'utf8'), ts.ScriptTarget.Latest, false);
    return new Map(source.statements.filter(ts.isVariableStatement)
      .flatMap(node => [...node.declarationList.declarations])
      .filter(node => ts.isIdentifier(node.name) && node.initializer && ts.isObjectLiteralExpression(node.initializer))
      .map(node => [node.name.text, node.initializer]));
  } };
}

function properties(node) {
  if (!node || !ts.isObjectLiteralExpression(node)) throw new Error('Expected a translation table');
  return node.properties.map(property => {
    if (!ts.isPropertyAssignment(property) ||
        (!ts.isIdentifier(property.name) && !ts.isStringLiteral(property.name))) {
      throw new Error('Expected a named translation property');
    }
    return [property.name.text, property.initializer];
  });
}

function strings(node) {
  return properties(node).map(([key, value]) => {
    if (!ts.isStringLiteralLike(value)) throw new Error('Expected a string translation for ' + key);
    return [key, value.text];
  });
}

// Keep the translation source and regeneration commands intact. Each
// selected locale needs one chunk containing generated strings and overrides.
export function lazyDictionaries() {
  let filenames;
  let cached;
  function readDictionaries() {
    const [automatic, manual] = filenames.map(readTables);
    const stamp = automatic.stamp + ':' + manual.stamp;
    if (cached?.stamp === stamp) return cached.dictionaries;
    const overrides = manual.read();
    const dictionaries = new Map(
      properties(automatic.read().get('AUTO')).map(([lang, table]) => [lang, new Map(strings(table))]),
    );
    for (const [lang, name] of properties(overrides.get('DICTS'))) {
      if (lang === 'en') continue; // Eager English fallback, also used in first run.
      if (!ts.isIdentifier(name)) throw new Error('Expected a named override table for ' + lang);
      const entries = dictionaries.get(lang) ?? new Map();
      for (const [key, translation] of strings(overrides.get(name.text))) entries.set(key, translation);
      dictionaries.set(lang, entries);
    }
    cached = { stamp, dictionaries };
    return dictionaries;
  }
  return {
    name: 'arbuz-lazy-dictionaries',
    configResolved(config) {
      filenames = ['i18n-auto.ts', 'i18n.ts'].map(name => resolve(config.root, 'src/lib', name));
    },
    resolveId(id) { return id === index || id.startsWith(dictionary) ? '\0' + id : undefined; },
    load(id) {
      if (id !== '\0' + index && !id.startsWith('\0' + dictionary)) return undefined;
      for (const filename of filenames) this.addWatchFile(filename);
      const entries = readDictionaries();
      if (id === '\0' + index) {
        const imports = [...entries.keys()].map(lang =>
          `[${JSON.stringify(lang)}, () => import(${JSON.stringify(dictionary + lang)})]`);
        return `const languages = new Map([${imports.join(',')}]);
          export async function loadDictionary(lang) { return (await languages.get(lang)?.())?.default; }`;
      }
      return `export default ${JSON.stringify(Object.fromEntries(entries.get(id.slice(1 + dictionary.length)) ?? []))};`;
    },
  };
}
