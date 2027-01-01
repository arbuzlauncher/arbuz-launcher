// Вкладка «Безопасность»: сканер модов профиля.
//
// Формулировки — «найдены подозрительные признаки», не «вирус»: решение
// всегда остаётся за пользователем. Карантин из параноидального режима
// можно вернуть в mods/ или удалить отсюда.
import { useCallback, useEffect, useRef, useState } from 'react';
import { openUrl } from '@tauri-apps/plugin-opener';
import { api, type AiNote, type Instance, type InstancePatch, type ModReport } from '../lib/api';
import { useT } from '../lib/i18n';
import { askConfirm, flushConfig, flushInstance, saveInstance, useStore } from '../store';
import { Seg, Toggle } from './Controls';

const LEVEL_LABEL: Record<string, string> = {
  ok: 'Признаков не найдено',
  suspicious: 'Подозрительные признаки',
  danger: 'Опасные признаки',
};

const MODE_LABEL: Record<string, string> = {
  normal: 'Обычный',
  strict: 'Усиленный',
  paranoid: 'Параноидальный',
};

const AI_ASSESSMENT: Record<string, string> = {
  benign: 'похоже на ложные срабатывания',
  suspicious: 'признаки требуют внимания',
  malicious: 'паттерн подозрительный',
};

export function ScannerTab({ inst }: { inst: Instance }) {
  const config = useStore(s => s.config);
  const t = useT();
  const [reports, setReports] = useState<ModReport[] | null>(null);
  const scanSeq = useRef(0);
  const [scanError, setScanError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [quarantine, setQuarantine] = useState<string[]>([]);
  const [quarantineError, setQuarantineError] = useState<string | null>(null);
  const [openFile, setOpenFile] = useState<string | null>(null);
  const [aiNotes, setAiNotes] = useState<Record<string, AiNote | null>>({});

  const enabled = config.scannerEnabled;
  const mode = inst.scannerMode || config.scannerMode || 'normal';
  const upd = (patch: InstancePatch) => saveInstance(inst.id, patch);

  const rescan = useCallback(async () => {
    const request = ++scanSeq.current;
    setBusy(true);
    setScanError(null);
    setQuarantineError(null);
    setReports(null);
    setQuarantine([]);
    setOpenFile(null);
    setAiNotes({});
    try {
      await Promise.all([flushConfig(), flushInstance(inst.id)]);
      if (request !== scanSeq.current) return;
      // These are independent operations. A broken quarantine directory
      // must not suppress a valid scan result, nor vice versa.
      await Promise.all([
        api.scanMods(inst.id).then(
          (list) => { if (request === scanSeq.current) setReports(list); },
          (error: unknown) => { if (request === scanSeq.current) setScanError(String(error)); },
        ),
        api.scannerQuarantine(inst.id).then(
          (list) => { if (request === scanSeq.current) setQuarantine(list); },
          (error: unknown) => { if (request === scanSeq.current) setQuarantineError(String(error)); },
        ),
      ]);
    } catch (e) {
      if (request === scanSeq.current) {
        setReports(null);
        setScanError(String(e));
      }
    } finally {
      if (request === scanSeq.current) setBusy(false);
    }
  }, [inst.id]);

  useEffect(() => {
    void rescan();
    return () => { ++scanSeq.current; };
  }, [rescan, mode, inst.gameDir]);

  const danger = reports?.filter((r) => r.level === 'danger' && !r.unverified) ?? [];
  const unverified = reports?.filter((r) => r.unverified) ?? [];
  const originReview = reports?.filter((r) => r.originReviewOnly) ?? [];
  const suspicious = reports?.filter((r) => r.level === 'suspicious' && !r.originReviewOnly) ?? [];
  const clean = reports?.filter((r) => r.level === 'ok') ?? [];

  const allow = async (r: ModReport, value: boolean) => {
    const ok = value
      ? await askConfirm({
          title: t('Исключить файл из проверок?'),
          text: t('«{name}» больше не будет блокировать запуск — только если вы уверены в его происхождении.', { name: r.name }),
          yes: t('Исключить'),
          danger: true,
        })
      : true;
    if (!ok) return;
    try {
      await api.scannerAllowMod(inst.id, r.file, value, r.sha256);
      await rescan();
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  const restore = async (name: string) => {
    try {
      await api.scannerQuarantineRestore(inst.id, name);
      await rescan();
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  const drop = async (name: string) => {
    const ok = await askConfirm({
      title: t('Удалить файл из карантина?'),
      text: t('«{name}» будет удалён безвозвратно.', { name }),
      yes: t('Удалить'),
      danger: true,
    });
    if (!ok) return;
    try {
      await api.scannerQuarantineDelete(inst.id, name);
      await rescan();
    } catch (e) {
      useStore.getState().toastMsg(String(e));
    }
  };

  const askAi = async (r: ModReport) => {
    const request = scanSeq.current;
    setAiNotes((n) => ({ ...n, [r.sha256]: null }));
    try {
      const lang = useStore.getState().config.lang;
      const note = await api.aiScanNote(inst.id, r.file, lang);
      if (request !== scanSeq.current) return;
      setAiNotes((n) => ({ ...n, [r.sha256]: note }));
    } catch (e) {
      if (request !== scanSeq.current) return;
      setAiNotes((n) => {
        const copy = { ...n };
        delete copy[r.sha256];
        return copy;
      });
      useStore.getState().toastMsg(String(e));
    }
  };

  return (
    <div style={{ maxWidth: 860 }}>
      <div className="sw">
        <div>
          <b style={{ fontWeight: 500 }}>{t('Сканер модов')}</b>
          <div className="hint">
            {enabled
              ? t('Включён в настройках лаунчера. Режим: {mode}.', {
                  mode: t(MODE_LABEL[mode] ?? mode),
                })
              : t('Выключен в настройках лаунчера — запуск не проверяется.')}
          </div>
        </div>
        <Toggle
          label={t('Сканер модов')}
          on={enabled}
          onClick={() => useStore.getState().setConfig({ ...useStore.getState().config, scannerEnabled: !enabled })}
        />
      </div>

      <label className="l" style={{ marginTop: 14 }}>
        {t('Режим для этого профиля')}
      </label>
      <Seg
        items={[
          ['', t('Как в лаунчере')],
          ['normal', t('Обычный')],
          ['strict', t('Усиленный')],
          ['paranoid', t('Параноидальный')],
        ]}
        value={inst.scannerMode ?? ''}
        onPick={(v) => upd({ scannerMode: v || null })}
      />
      <div className="hint" style={{ marginTop: 6 }}>
        {mode === 'normal' &&
          t('Обычный: блокируется запуск только при опасных признаках; подозрительные — на ваше усмотрение.')}
        {mode === 'strict' &&
          t('Усиленный: более строгая оценка значимых признаков; обычные возможности модов не блокируют запуск.')}
        {mode === 'paranoid' &&
          t('Параноидальный: проверяет происхождение и значимые признаки; неизвестный хеш требует подтверждения.')}
      </div>

      <div className="row" style={{ justifyContent: 'space-between', alignItems: 'center', marginTop: 18 }}>
        <label className="l" style={{ marginTop: 0 }}>
          {t('Результаты проверки')}
        </label>
        <button className="btn sm" disabled={busy} onClick={() => void rescan()}>
          {busy ? t('Сканирование…') : t('Сканировать')}
        </button>
      </div>

      {scanError && <p role="alert">{t('Проверку не удалось завершить.')} {scanError}</p>}
      {reports === null && !scanError && busy && <div className="hint">{t('Сканирование…')}</div>}

      {reports !== null && (
        <div className="panel" style={{ padding: '6px 18px' }}>
          <div className="row g8" style={{ padding: '8px 0', flexWrap: 'wrap' }}>
            <span className="lab">{t('Всего: {n}', { n: reports.length })}</span>
            <span className="lab" style={{ color: 'var(--err, #d9503f)' }}>
              {t('опасных: {n}', { n: danger.length })}
            </span>
            <span className="lab" style={{ color: 'var(--warn, #d9a63a)' }}>
              {t('подозрительных: {n}', { n: suspicious.length })}
            </span>
            {originReview.length > 0 && (
              <span className="lab" style={{ color: 'var(--warn)' }}>
                {t('проверить происхождение: {n}', { n: originReview.length })}
              </span>
            )}
            {unverified.length > 0 && (
              <span className="lab" style={{ color: 'var(--warn)' }}>
                {t('не проверено: {n}', { n: unverified.length })}
              </span>
            )}
            <span className="lab" style={{ color: 'var(--pri)' }}>
              {t('чистых: {n}', { n: clean.length })}
            </span>
          </div>

          {reports.length === 0 && (
            <div className="hint" style={{ paddingBottom: 12 }}>
              {t('В папках профиля нет архивов для проверки.')}
            </div>
          )}

          {reports.map((r) => (
            <div key={r.file} className="scan-item" style={{ borderTop: '1px solid var(--ln)' }}>
              <button
                type="button"
                className="row"
                aria-expanded={openFile === r.file}
                style={{ width: '100%', background: 'none', border: 0, color: 'inherit', font: 'inherit', textAlign: 'start', justifyContent: 'space-between', alignItems: 'center', padding: '10px 0', cursor: 'pointer' }}
                onClick={() => setOpenFile(openFile === r.file ? null : r.file)}
              >
                <span style={{ minWidth: 0 }}>
                  <b style={{ fontWeight: 500 }}>{r.name}</b>
                  <span className="hint" style={{ marginLeft: 8, fontFamily: 'ui-monospace,monospace' }}>
                    {r.file}
                  </span>
                  <span className="hint" style={{ display: 'block' }}>
                    {r.unverified ? t('Архив не удалось полностью проверить') : r.originReviewOnly ? t('Происхождение файла требует подтверждения') : t(LEVEL_LABEL[r.level] ?? r.level)}
                    {r.incomplete && !r.unverified ? t(' · проверка неполная') : ''}
                    {r.knownHash
                      ? t(' · хеш найден в каталоге')
                      : r.offlineLookup
                        ? t(' · проверка хеша в каталогах недоступна')
                        : r.sha256 ? t(' · хеш не найден в каталогах') : ''}
                    {r.allowed ? t(' · исключение для запуска') : ''}
                  </span>
                </span>
                <span className="row g8" style={{ flex: 'none' }}>
                  <span
                    className="lab"
                    style={{
                      color:
                        r.unverified
                          ? 'var(--warn)'
                          : r.level === 'danger'
                          ? 'var(--err, #d9503f)'
                          : r.level === 'suspicious'
                            ? 'var(--warn)'
                            : 'var(--pri)',
                      fontWeight: 600,
                    }}
                  >
                    {r.unverified || r.originReviewOnly ? '—' : r.score}
                  </span>
                </span>
              </button>

              {openFile === r.file && (
                <div style={{ paddingBottom: 12 }}>
                  {r.findings.length === 0 ? (
                    <div className="hint">{t('Причин для оценки нет — признаков не найдено.')}</div>
                  ) : (
                    <div className="hint" style={{ marginBottom: 6 }}>
                      {t('Найденные признаки (веса не суммируются напрямую):')}
                    </div>
                  )}
                  {r.findings.map((f, i) => (
                    <div
                      key={i}
                      className="row"
                      style={{ justifyContent: 'space-between', gap: 12, padding: '5px 0', borderTop: '1px dashed var(--ln)' }}
                    >
                      <div style={{ minWidth: 0 }}>
                        <div style={{ fontSize: 13 }}>{t(f.what)}</div>
                        <div className="hint" style={{ fontFamily: 'ui-monospace,monospace' }}>
                          {f.rule} · {f.place}
                          {f.hard ? t(' · не гасится известностью мода') : ''}
                        </div>
                      </div>
                      <span className="lab" style={{ flex: 'none' }}>
                        {f.weight}
                      </span>
                    </div>
                  ))}
                  <div className="row g8" style={{ marginTop: 10, flexWrap: 'wrap' }}>
                    {r.level !== 'ok' && !r.unverified && !r.originReviewOnly && config.aiScanner && (
                      <button
                        className="btn sm"
                        disabled={aiNotes[r.sha256] === null}
                        onClick={() => void askAi(r)}
                      >
                        {aiNotes[r.sha256] === null
                          ? t('ИИ думает…')
                          : aiNotes[r.sha256]
                            ? t('Обновить ИИ-заметку')
                            : t('ИИ-заметка')}
                      </button>
                    )}
                    {r.level === 'danger' && !r.unverified && r.modrinthProject && (
                      <button
                        className="btn sm"
                        onClick={() =>
                          void openUrl('https://modrinth.com/report').catch((e) =>
                            useStore.getState().toastMsg(String(e)),
                          )
                        }
                      >
                        {t('Пожаловаться на Modrinth')}
                      </button>
                    )}
                    {r.allowed ? (
                      <button className="btn sm" onClick={() => void allow(r, false)}>
                        {t('Снова проверять')}
                      </button>
                    ) : !r.findings.some(f => ["r11_hash", "r6_unreadable", "r6_limits", "r6_traversal"].includes(f.code)) && (
                      <button className="btn sm" onClick={() => void allow(r, true)}>
                        {t('Исключить из проверок')}
                      </button>
                    )}
                  </div>
                  {aiNotes[r.sha256] && (
                    (() => {
                      const n = aiNotes[r.sha256];
                      return (
                    <div className="panel" style={{ marginTop: 10, padding: 12 }}>
                      <div className="hint" style={{ marginBottom: 4 }}>
                        {t('ИИ-заметка (не приговор): {a}, уверенность {c}%', {
                          a: t(AI_ASSESSMENT[n!.assessment] ?? n!.assessment),
                          c: Math.round(n!.confidence * 100),
                        })}
                      </div>
                      <div style={{ fontSize: 13 }}>{n!.note}</div>
                      <div className="hint" style={{ marginTop: 4 }}>
                        {t('Модель: {m}. Оценка сканера при этом не меняется.', {
                          m: n!.model,
                        })}
                      </div>
                    </div>
                      );
                    })()
                  )}
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {quarantineError && <p role="alert">{t('Не удалось прочитать карантин.')} {quarantineError}</p>}
      {quarantine.length > 0 && (
        <>
          <label className="l" style={{ marginTop: 18 }}>
            {t('Карантин')}
          </label>
          <div className="panel" style={{ padding: '6px 18px' }}>
            <div className="hint" style={{ padding: '8px 0' }}>
              {t('Файлы, перемещённые сканером. Они не запускаются с игрой.')}
            </div>
            {quarantine.map((name) => (
              <div
                key={name}
                className="row"
                style={{ justifyContent: 'space-between', alignItems: 'center', padding: '8px 0', borderTop: '1px solid var(--ln)' }}
              >
                <b style={{ fontWeight: 500, fontFamily: 'ui-monospace,monospace' }}>{name}</b>
                <div className="row g8">
                  <button className="btn sm" onClick={() => void restore(name)}>
                    {t('Вернуть в mods')}
                  </button>
                  <button className="btn sm" onClick={() => void drop(name)}>
                    {t('Удалить')}
                  </button>
                </div>
              </div>
            ))}
          </div>
        </>
      )}
    </div>
  );
}
