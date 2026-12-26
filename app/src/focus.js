// Runs in every frame, in a world of its own that the page cannot reach. Reports selected text
// fields for the on-screen keyboard, and a corner held with the mouse, which opens the settings.
(() => {
  const CORNER = 90, HOLD = 5000;
  let latest = null;
  // The binding arrives a moment after the page has started.
  const deliver = () => {
    if (typeof flkFocus !== 'function') return setTimeout(deliver, 50);
    if (latest) flkFocus(JSON.stringify(latest));
    latest = null;
  };
  const send = message => { latest = message; deliver(); };
  let touched = null, corner = 0;

  function kind(field) {
    if (!field || field.disabled || field.readOnly) return null;
    const mode = field.inputMode;
    if (mode === 'none') return null;
    if (field.isContentEditable) return 'text';
    if (field.tagName !== 'TEXTAREA' && field.tagName !== 'INPUT') return null;
    if (['numeric', 'decimal'].includes(mode)) return 'number';
    if (['tel', 'email', 'url'].includes(mode)) return mode;
    if (field.tagName === 'TEXTAREA') return 'text';
    return { text: 'text', search: 'text', password: 'text', number: 'number', date: 'number', time: 'number', 'datetime-local': 'number', month: 'number', week: 'number', tel: 'tel', email: 'email', url: 'url' }[field.type] ?? null;
  }
  const fields = field => [...(field.form?.elements ?? [])].filter(kind);
  const next = field => { const all = fields(field); return all[all.indexOf(field) + 1]; };
  function action(field) {
    if (field.isContentEditable || field.tagName === 'TEXTAREA') return 'newline';
    if (next(field)) return 'next';
    return field.type === 'search' || field.enterKeyHint === 'search' ? 'search' : field.type === 'url' ? 'open' : 'ok';
  }
  function selected() {
    let field = document.activeElement;
    while (field?.shadowRoot?.activeElement) field = field.shadowRoot.activeElement;
    return kind(field) ? field : null;
  }
  function report() {
    const field = selected();
    if (!field) return send({ focus: null });
    // Without a touch the place inside the frame has to do.
    const box = field.getBoundingClientRect(), y = touched ?? (box.top + box.height / 2) / innerHeight;
    send({ focus: { kind: kind(field), action: action(field), y, width: screen.width, height: screen.height } });
  }

  addEventListener('focusin', report, true);
  addEventListener('focusout', () => setTimeout(() => { if (!selected()) send({ focus: null }); }), true);
  addEventListener('pointerdown', event => {
    if (!event.isTrusted) return;
    touched = event.screenY / screen.height;
    // Touching the field again brings back a keyboard that was put away.
    if (selected() && event.composedPath().includes(selected())) report();
    clearTimeout(corner);
    // Fingers are noticed by flk itself, see touch.rs.
    if (event.pointerType === 'mouse' && event.screenX < CORNER && event.screenY < CORNER) corner = setTimeout(() => send({ corner: true }), HOLD);
  }, true);
  for (const type of ['pointerup', 'pointercancel']) addEventListener(type, () => clearTimeout(corner), true);
  addEventListener('pointermove', event => { if (event.screenX >= CORNER || event.screenY >= CORNER) clearTimeout(corner); }, true);

  // Called by flk when the key "Next" is pressed.
  globalThis.flkNext = () => next(selected())?.focus();
})();
