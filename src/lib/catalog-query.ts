import { useEffect, useState } from 'react';
import { api, type CatalogSearch, type SearchArgs } from './api';

type QueryResult = { status: 'ready'; data: CatalogSearch } | { status: 'error' };
const loading = { status: 'loading' } as const;

/** A result belongs to one immutable query. Never display a previous query's actions. */
export function useCatalogQuery(args: SearchArgs, revision: number, wait = 0): QueryResult | typeof loading {
  const [snapshot, setSnapshot] = useState<{ args: SearchArgs; revision: number; result: QueryResult }>();
  useEffect(() => {
    let alive = true;
    const timer = window.setTimeout(() => {
      void api.searchCatalog(args).then((data) => {
        if (alive) setSnapshot({ args, revision, result: { status: 'ready', data } });
      }).catch(() => {
        if (alive) setSnapshot({ args, revision, result: { status: 'error' } });
      });
    }, wait);
    return () => { alive = false; window.clearTimeout(timer); };
  }, [args, revision, wait]);
  return snapshot?.args === args && snapshot.revision === revision ? snapshot.result : loading;
}
