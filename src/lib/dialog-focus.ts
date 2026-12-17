import { useLayoutEffect, useRef, type RefObject } from 'react';

const FOCUSABLE = 'button:not([disabled]), a[href], input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
const dialogs: { element: HTMLElement; first: () => HTMLElement }[] = [];
let background: HTMLElement[] = [];

function updateInert() {
  for (const element of background) element.inert = false;
  background = [];
  const active = dialogs[dialogs.length - 1]?.element;
  if (!active) return;
  // Leave the live region and light-dismiss surface available; no other
  // app branch can be focused while this modal is active.
  let branch = active.closest('.ov') ?? active;
  while (branch.parentElement?.closest('#win')) {
    for (const sibling of branch.parentElement.children) {
      if (sibling !== branch && sibling instanceof HTMLElement && !sibling.inert && !sibling.matches('[role="status"]')) {
        sibling.inert = true;
        background.push(sibling);
      }
    }
    branch = branch.parentElement;
  }
}

/** Constrain keyboard and AT focus to the top modal and restore its opener. */
export function useDialogFocus(
  ref: RefObject<HTMLElement>,
  open: boolean,
  close: () => void,
  fallback?: string,
) {
  const closeRef = useRef(close);
  useLayoutEffect(() => { closeRef.current = close; }, [close]);
  useLayoutEffect(() => {
    const dialog = ref.current;
    if (!open || !dialog) return;
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const focusable = () => [...dialog.querySelectorAll<HTMLElement>(FOCUSABLE)].filter(
      (element) => element.tabIndex >= 0 && element.getClientRects().length > 0,
    );
    const first = () => dialog.querySelector<HTMLElement>('[data-dialog-initial]') ?? focusable()[0] ?? dialog;
    const entry = { element: dialog, first };
    const isTop = () => dialogs[dialogs.length - 1] === entry;
    const guard = (event: FocusEvent) => {
      if (isTop() && event.target instanceof Node && !dialog.contains(event.target)) first().focus({ preventScroll: true });
    };
    const keyboard = (event: KeyboardEvent) => {
      if (!isTop()) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopImmediatePropagation();
        closeRef.current();
        return;
      }
      if (event.key !== 'Tab') return;
      const items = focusable();
      const index = items.findIndex((element) => element === document.activeElement);
      if (items.length === 0 || index < 0 || (event.shiftKey ? index === 0 : index === items.length - 1)) {
        event.preventDefault();
        (items[event.shiftKey ? items.length - 1 : 0] ?? dialog).focus();
      }
    };
    dialogs.push(entry);
    updateInert();
    document.addEventListener('keydown', keyboard, true);
    document.addEventListener('focusin', guard);
    first().focus({ preventScroll: true });
    return () => {
      document.removeEventListener('keydown', keyboard, true);
      document.removeEventListener('focusin', guard);
      const wasTop = isTop();
      dialogs.splice(dialogs.indexOf(entry), 1);
      updateInert();
      if (!wasTop) return;
      const next = dialogs[dialogs.length - 1];
      const opener = previous?.isConnected && previous !== document.body ? previous : null;
      const target = next
        ? (next.element.contains(opener) ? opener : next.first())
        : (opener ?? (fallback ? document.querySelector<HTMLElement>(fallback) : null));
      target?.focus({ preventScroll: true });
    };
  }, [ref, open, fallback]);
}
