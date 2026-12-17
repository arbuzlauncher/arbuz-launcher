import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import ts from 'typescript';

// Keep the generated source and regeneration scripts unchanged. Vite turns
// each language into its own async module without evaluating generated code.
const index = 'virtual:arbuz-auto-i18n';
const dictionary = `${index}/`;

export function lazyDictionaries() {
  let filename;
  let input;
  let dictionaries;
  function readDictionaries() {
    const next = readFileSync(filename, 'utf8');
    if (next === input && dictionaries) return dictionaries;
    const source = ts.createSourceFile(filename, next, ts.ScriptTarget.Latest, true);
    const auto = source.statements.filter(ts.isVariableStatement)
      .flatMap((node) => [...node.declarationList.declarations])
      .find((declaration) => declaration.name.getText(source) === 'AUTO')?.initializer;
    if (!auto || !ts.isObjectLiteralExpression(auto)) throw new Error('Expected generated AUTO dictionary');
    const map = new Map();
    for (const property of auto.properties) {
      if (!ts.isPropertyAssignment(property) || !ts.isObjectLiteralExpression(property.initializer)) {
        throw new Error('Expected a language dictionary in AUTO');
      }
      if (!ts.isIdentifier(property.name) && !ts.isStringLiteral(property.name)) throw new Error('Invalid language key');
      map.set(property.name.text, property.initializer.getText(source));
    }
    input = next;
    dictionaries = map;
    return map;
  }
  return {
    name: 'arbuz-lazy-dictionaries',
    configResolved(config) { filename = resolve(config.root, 'src/lib/i18n-auto.ts'); },
    resolveId(id) { return id === index || id.startsWith(dictionary) ? `\0${id}` : undefined; },
    load(id) {
      if (id !== `\0${index}` && !id.startsWith(`\0${dictionary}`)) return undefined;
      this.addWatchFile(filename);
      const entries = readDictionaries();
      if (id === `\0${index}`) {
        return `const languages = new Map([${[...entries.keys()].map((lang) => {
          return `[${JSON.stringify(lang)}, () => import(${JSON.stringify(dictionary + lang)})]`;
        }).join(',')}]);
        export async function loadAutoDictionary(lang) { return (await languages.get(lang)?.())?.default; }`;
      }
      return `export default ${entries.get(id.slice(1 + dictionary.length)) ?? '{}'};`;
    },
  };
}
