// prowl's code that runs inside the page, as one object expression: Rust sends
// `(<this file>).snapshot({...})` and the like through Runtime.evaluate, so every
// function here must be self-contained (no outer variables besides the object
// itself, reached as `this`). The page's own scripts share this world.
({
  /**
   * The visible page as compact lines: headings as `#`, list items as `- `,
   * table rows as `a | b | c`, and every control as `[e12 button "Save"]`
   * with its state. Hidden elements are left out.
   */
  snapshot(args) {
        const REF = args.refAttr;
        const counter = window;
        const SKIP = { script: true, style: true, noscript: true, template: true, head: true, meta: true, link: true, path: true };
        const INPUT_ROLE = {
            checkbox: 'checkbox', radio: 'radio', button: 'button', submit: 'button', reset: 'button', image: 'button',
            range: 'slider', number: 'spinbutton', search: 'searchbox', file: 'file',
        };
        /** Controls whose content is their name: nothing inside them is read separately. */
        const LEAF = {
            button: true, link: true, checkbox: true, radio: true, switch: true, tab: true, menuitem: true, menuitemcheckbox: true,
            menuitemradio: true, option: true, slider: true, spinbutton: true, textbox: true, searchbox: true, file: true, combobox: true,
        };
        const CONTAINER = { listbox: true, treeitem: true, tree: true, menu: true, menubar: true, tablist: true, radiogroup: true };
        const clean = (s) => s.replace(/\s+/g, ' ').trim();
        const cut = (s, n) => (s.length > n ? `${s.slice(0, n - 1)}…` : s);
        let lines = [];
        let buf = [];
        let prefix = '';
        /** The line being built holds a control; outside headings and table cells, each control gets its own line. */
        let hasControl = false;
        let oneLine = false;
        const flush = () => {
            const text = cut(clean(buf.join('')), 400);
            buf = [];
            hasControl = false;
            if (text !== '') {
                lines.push(prefix + text);
                prefix = '';
            }
        };
        const isControl = (el) => el instanceof HTMLInputElement || el instanceof HTMLSelectElement || el instanceof HTMLTextAreaElement;
        const hidden = (el) => {
            if (el instanceof HTMLElement && el.hidden)
                return true;
            if (el.getAttribute('aria-hidden') === 'true')
                return true;
            const s = getComputedStyle(el);
            if (s.display === 'none' || s.visibility === 'hidden' || s.visibility === 'collapse')
                return true;
            // Styled checkboxes and radios hide the real input with opacity 0; it still works.
            if (s.opacity === '0' && !isControl(el))
                return true;
            return s.display !== 'contents' && el.getClientRects().length === 0;
        };
        const roleOf = (el) => {
            const explicit = el.getAttribute('role')?.trim().split(/\s+/)[0];
            if (explicit && explicit !== 'presentation' && explicit !== 'none' && explicit !== 'generic')
                return explicit;
            const tag = el.localName;
            if (tag === 'a' || tag === 'area')
                return el.hasAttribute('href') ? 'link' : undefined;
            if (tag === 'button' || tag === 'summary')
                return 'button';
            if (tag === 'select')
                return el.multiple ? 'listbox' : 'combobox';
            if (tag === 'textarea')
                return 'textbox';
            if (tag === 'input')
                return INPUT_ROLE[el.type] ?? 'textbox';
            if (/^h[1-6]$/.test(tag))
                return 'heading';
            if (tag === 'dialog')
                return 'dialog';
            if (tag === 'table')
                return 'table';
            if (tag === 'li')
                return 'listitem';
            if (el instanceof HTMLElement && el.isContentEditable && el.hasAttribute('contenteditable'))
                return 'textbox';
            return undefined;
        };
        const refOf = (el) => {
            let ref = el.getAttribute(REF);
            if (!ref) {
                counter.__prowlNext = (counter.__prowlNext ?? 0) + 1;
                ref = `e${counter.__prowlNext}`;
                el.setAttribute(REF, ref);
            }
            return ref;
        };
        const nameOf = (el) => {
            const aria = el.getAttribute('aria-label');
            if (aria && clean(aria))
                return clean(aria);
            const by = el.getAttribute('aria-labelledby');
            if (by) {
                const text = clean(by.split(/\s+/).map((id) => document.getElementById(id)?.textContent ?? '').join(' '));
                if (text)
                    return text;
            }
            if (isControl(el)) {
                const control = el;
                const labels = clean([...(control.labels ?? [])].map((l) => l.innerText).join(' '));
                if (labels)
                    return labels;
                if (el instanceof HTMLInputElement && (el.type === 'button' || el.type === 'submit' || el.type === 'reset'))
                    return clean(el.value);
                const placeholder = el.getAttribute('placeholder');
                if (placeholder && clean(placeholder))
                    return clean(placeholder);
                return clean(el.getAttribute('title') ?? '');
            }
            if (el instanceof HTMLImageElement)
                return clean(el.alt);
            const text = clean(el instanceof HTMLElement ? el.innerText : (el.textContent ?? ''));
            return text || clean(el.getAttribute('title') ?? '');
        };
        const control = (el, role) => {
            const parts = [`${refOf(el)} ${role}`];
            const name = cut(nameOf(el), 80);
            if (name)
                parts.push(JSON.stringify(name));
            if (el instanceof HTMLSelectElement) {
                const chosen = [...el.selectedOptions].map((o) => clean(o.text)).join(', ');
                if (chosen)
                    parts.push(`= ${JSON.stringify(cut(chosen, 80))}`);
                if (el.options.length <= 12)
                    parts.push(`options: ${[...el.options].map((o) => cut(clean(o.text), 40)).join(' | ')}`);
                else
                    parts.push(`${el.options.length} options`);
            }
            else if (el instanceof HTMLInputElement && (el.type === 'checkbox' || el.type === 'radio')) {
                parts.push(el.checked ? 'checked' : 'unchecked');
            }
            else if (el instanceof HTMLInputElement && el.type === 'file') {
                parts.push(`${el.files?.length ?? 0} files`);
            }
            else if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) {
                const value = el.value;
                if (value !== '' && value !== name)
                    parts.push(el.type === 'password' ? '= "•••"' : `= ${JSON.stringify(cut(value, 120))}`);
            }
            else if (el instanceof HTMLElement && el.isContentEditable && role === 'textbox') {
                const value = clean(el.innerText);
                if (value !== '' && value !== name)
                    parts.push(`= ${JSON.stringify(cut(value, 120))}`);
            }
            const checked = el.getAttribute('aria-checked');
            if (checked !== null && !(el instanceof HTMLInputElement))
                parts.push(checked === 'true' ? 'checked' : checked === 'mixed' ? 'mixed' : 'unchecked');
            const expanded = el.getAttribute('aria-expanded');
            if (expanded !== null)
                parts.push(expanded === 'true' ? 'expanded' : 'collapsed');
            if (el.getAttribute('aria-selected') === 'true')
                parts.push('selected');
            if (el.getAttribute('aria-pressed') === 'true')
                parts.push('pressed');
            if (el.getAttribute('aria-current') && el.getAttribute('aria-current') !== 'false')
                parts.push('current');
            if (el.disabled || el.getAttribute('aria-disabled') === 'true')
                parts.push('disabled');
            if (el.required || el.getAttribute('aria-required') === 'true')
                parts.push('required');
            if (el.readOnly || el.getAttribute('aria-readonly') === 'true')
                parts.push('readonly');
            if (el.getAttribute('aria-invalid') === 'true')
                parts.push('invalid');
            if (role === 'link') {
                const href = el.href;
                if (href && !href.startsWith('javascript:')) {
                    const url = new URL(href, location.href);
                    const shown = url.origin === location.origin ? url.pathname + url.search + url.hash : href;
                    if (shown !== '#' && shown !== location.pathname + '#')
                        parts.push(`→ ${cut(shown, 80)}`);
                }
            }
            return `[${parts.join(' ')}]`;
        };
        /** The text of an element on one line, controls included. */
        const collect = (el) => {
            const saved = { lines, buf, prefix, hasControl, oneLine };
            lines = [];
            buf = [];
            prefix = '';
            oneLine = true;
            children(el).forEach(visit);
            flush();
            const text = lines.join(' ');
            ({ lines, buf, prefix, hasControl, oneLine } = saved);
            return text;
        };
        const children = (el) => {
            if (el instanceof HTMLSlotElement) {
                const assigned = el.assignedNodes({ flatten: true });
                return assigned.length > 0 ? assigned : [...el.childNodes];
            }
            return [...(el.shadowRoot ?? el).childNodes];
        };
        const table = (el) => {
            const caption = el instanceof HTMLTableElement && el.caption ? clean(el.caption.innerText) : '';
            if (caption)
                lines.push(`[table "${cut(caption, 80)}"]`);
            const rows = el instanceof HTMLTableElement ? [...el.rows] : [...el.querySelectorAll('[role=row]')];
            for (const row of rows) {
                if (hidden(row))
                    continue;
                const cells = row instanceof HTMLTableRowElement ? [...row.cells] : [...row.querySelectorAll('[role=cell],[role=gridcell],[role=columnheader],[role=rowheader]')];
                const text = cells.filter((c) => !hidden(c)).map((c) => collect(c)).join(' | ');
                if (clean(text.replace(/\|/g, '')))
                    lines.push(cut(text, 600));
            }
        };
        const visit = (node) => {
            if (node.nodeType === Node.TEXT_NODE) {
                buf.push(node.textContent ?? '');
                return;
            }
            if (!(node instanceof Element))
                return;
            const el = node;
            const tag = el.localName;
            if (SKIP[tag] || hidden(el))
                return;
            // A label's text names its control; the control's line says it once.
            if (el instanceof HTMLLabelElement && el.control && !hidden(el.control)) {
                children(el).filter((n) => n instanceof Element).forEach(visit);
                return;
            }
            if (tag === 'br')
                return flush();
            const role = roleOf(el);
            if (role && (LEAF[role] || CONTAINER[role])) {
                if (hasControl && !oneLine)
                    flush();
                buf.push(` ${control(el, role)} `);
                hasControl = true;
                if (LEAF[role])
                    return;
            }
            else if (tag === 'iframe' || tag === 'frame') {
                flush();
                const title = el.getAttribute('title') || el.src;
                lines.push(`[frame ${JSON.stringify(cut(title, 80))} (not read)]`);
                return;
            }
            else if (tag === 'img' || role === 'img') {
                const alt = nameOf(el);
                if (alt)
                    buf.push(` [image ${JSON.stringify(cut(alt, 80))}] `);
                return;
            }
            else if (tag === 'svg') {
                const label = el.getAttribute('aria-label');
                if (label)
                    buf.push(` [image ${JSON.stringify(cut(clean(label), 80))}] `);
                return;
            }
            else if (tag === 'canvas' || tag === 'video') {
                const box = el.getBoundingClientRect();
                buf.push(` [${tag} ${Math.round(box.width)}×${Math.round(box.height)}] `);
                return;
            }
            else if (role === 'heading') {
                flush();
                const level = Number(el.getAttribute('aria-level') ?? tag.slice(1)) || 2;
                const text = collect(el);
                if (text)
                    lines.push(`${'#'.repeat(Math.min(level, 6))} ${cut(text, 200)}`);
                return;
            }
            else if (role === 'table' || role === 'grid') {
                flush();
                table(el);
                return;
            }
            else if (role === 'dialog' || role === 'alertdialog' || role === 'alert' || role === 'status') {
                flush();
                const name = el.getAttribute('aria-label') ?? '';
                lines.push(`[${role}${name ? ` ${JSON.stringify(cut(clean(name), 80))}` : ''}]`);
                children(el).forEach(visit);
                flush();
                if (role === 'dialog' || role === 'alertdialog')
                    lines.push(`[/${role}]`);
                return;
            }
            const display = getComputedStyle(el).display;
            const block = !display.startsWith('inline') && display !== 'contents';
            if (block || role === 'listitem')
                flush();
            if (role === 'listitem')
                prefix = '- ';
            children(el).forEach(visit);
            if (block || role === 'listitem')
                flush();
        };
        let root = document.body;
        if (args.scope) {
            root = document.querySelector(`[${REF}="${args.scope}"]`);
            if (!root)
                return { lines: [], missing: true };
            visit(root);
        }
        else if (root) {
            children(root).forEach(visit);
        }
        flush();
        // Repeated identical lines (icons, separators, list rows) are printed once.
        const out = [];
        for (let i = 0; i < lines.length; i++) {
            let n = 1;
            while (lines[i + n] === lines[i])
                n++;
            out.push(n > 1 ? `${lines[i]} (×${n})` : lines[i]);
            i += n - 1;
        }
        return { lines: out };
  },

  /** Installed before any page script: records when the document's elements or text last changed, for settling. */
  watch() {
    const w = window
    if (w.__prowlChanged !== undefined) return
    w.__prowlChanged = performance.now()
    // Attributes are left out: a spinner or a ticking class would keep the page "busy" for ever.
    new MutationObserver(() => {
      w.__prowlChanged = performance.now()
    }).observe(document, { subtree: true, childList: true, characterData: true })
  },

  /** Milliseconds since the document last changed; -1 when nothing watches it. */
  quiet() {
    const w = window
    return w.__prowlChanged === undefined ? -1 : performance.now() - w.__prowlChanged
  },

  /** The element with this ref, in the document or an open shadow root; null when it is gone. */
  find(attr, ref) {
    const selector = `[${attr}="${ref}"]`
    const search = (root) => {
      const hit = root.querySelector(selector)
      if (hit) return hit
      for (const el of root.querySelectorAll('*')) {
        const found = el.shadowRoot ? search(el.shadowRoot) : null
        if (found) return found
      }
      return null
    }
    return search(document)
  },

  /** Disabled as a user sees it: a disabled control (fieldsets included) or aria-disabled on it or around it. */
  disabled(el) {
    if (el.matches(':disabled')) return true
    return el.closest('[aria-disabled="true"]') !== null
  },

  /** The element's first box with an area, in viewport pixels. */
  box(el) {
    return [...el.getClientRects()].find((r) => r.width * r.height > 0.99)
  },

  /** Scrolls the element to the middle of the viewport unless it is fully in view already. */
  reveal(el) {
    const r = this.box(el) ?? el.getBoundingClientRect()
    if (r.top < 0 || r.left < 0 || r.bottom > innerHeight || r.right > innerWidth) {
      el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' })
    }
  },

  /** `<div class="overlay">`: names the element in the way. */
  describe(el) {
    if (!el) return 'nothing (outside the page)'
    const id = el.id ? ` id="${el.id}"` : ''
    const cls = typeof el.className === 'string' && el.className.trim() ? ` class="${el.className.trim().slice(0, 60)}"` : ''
    return `<${el.localName}${id}${cls}>`
  },

  /**
   * Where to point at an element for a click or hover, once it is visible, not moving and,
   * with `hit`, not covered by another element. `{ retry }` says why not yet.
   */
  async point(attr, ref, action, hit) {
    const el = this.find(attr, ref)
    if (!el) return { gone: true }
    if (action !== 'hover' && this.disabled(el)) return { disabled: true }
    if (getComputedStyle(el).visibility !== 'visible' || !this.box(el)) return { retry: 'is not visible' }
    this.reveal(el)
    const before = this.box(el)
    if (!before) return { retry: 'is not visible' }
    // Stable: the same box one frame later. Background tabs may not paint, so a timer ends the wait too.
    await new Promise((done) => {
      requestAnimationFrame(() => done())
      setTimeout(done, 100)
    })
    const after = this.box(el)
    if (!after || after.x !== before.x || after.y !== before.y || after.width !== before.width || after.height !== before.height) {
      return { retry: 'is moving' }
    }
    const x = after.left + after.width / 2
    const y = after.top + after.height / 2
    if (hit) {
      let target = document.elementFromPoint(x, y)
      while (target && target.shadowRoot) {
        const inner = target.shadowRoot.elementFromPoint(x, y)
        if (!inner || inner === target) break
        target = inner
      }
      const inside = (node) => {
        for (let n = node; n; n = n.parentNode || n.host) if (n === el) return true
        return false
      }
      // A click on a control's label reaches the control.
      const label = target && target.closest ? target.closest('label') : null
      if (!target || !(inside(target) || (label && label.control === el))) return { retry: `is covered by ${this.describe(target)}` }
    }
    return { x, y }
  },

  /** A checkbox's or radio's state: true, false, or null when it is neither. */
  checked(attr, ref) {
    const el = this.find(attr, ref)
    if (!el) return { gone: true }
    if (el instanceof HTMLInputElement && (el.type === 'checkbox' || el.type === 'radio')) return { checked: el.checked }
    const aria = el.getAttribute('aria-checked')
    if (aria === 'true' || aria === 'false' || aria === 'mixed') return { checked: aria === 'true' }
    return { checked: null }
  },

  /**
   * Gets a control ready for typing its new value: focused with its text selected
   * (`{ insert: true }`), or, for dates, colors and ranges, set directly (`{ done: true }`).
   */
  fill(attr, ref, value) {
    const el = this.find(attr, ref)
    if (!el) return { gone: true }
    if (getComputedStyle(el).visibility !== 'visible' || !this.box(el)) return { retry: 'is not visible' }
    if (this.disabled(el)) return { disabled: true }
    this.reveal(el)
    if (el instanceof HTMLInputElement) {
      const type = el.type.toLowerCase()
      const direct = ['color', 'date', 'time', 'datetime-local', 'month', 'range', 'week']
      const typed = ['', 'email', 'number', 'password', 'search', 'tel', 'text', 'url']
      if (!direct.includes(type) && !typed.includes(type)) return { error: `is an input of type "${type}", which cannot be filled` }
      if (el.readOnly) return { error: 'is read-only' }
      if (type === 'number' && value.trim() !== '' && Number.isNaN(Number(value))) return { error: 'is a number field; the value is not a number' }
      el.focus()
      if (direct.includes(type)) {
        el.value = value
        if (el.value !== value) return { error: `does not take "${value}" (malformed value)` }
        el.dispatchEvent(new Event('input', { bubbles: true, composed: true }))
        el.dispatchEvent(new Event('change', { bubbles: true }))
        return { done: true }
      }
      el.select()
      return { insert: true }
    }
    if (el instanceof HTMLTextAreaElement) {
      if (el.readOnly) return { error: 'is read-only' }
      el.focus()
      el.selectionStart = 0
      el.selectionEnd = el.value.length
      return { insert: true }
    }
    if (el instanceof HTMLElement && el.isContentEditable) {
      el.focus()
      const range = document.createRange()
      range.selectNodeContents(el)
      const selection = getSelection()
      selection.removeAllRanges()
      selection.addRange(range)
      return { insert: true }
    }
    return { error: 'is not a text field' }
  },

  /** Focuses an element, for keys and typing aimed at it. */
  focus(attr, ref) {
    const el = this.find(attr, ref)
    if (!el) return { gone: true }
    if (this.disabled(el)) return { disabled: true }
    this.reveal(el)
    el.focus()
    return {}
  },

  /** Picks the option whose label is `value`, else whose value is; fires input and change. */
  select(attr, ref, value) {
    const el = this.find(attr, ref)
    if (!el) return { gone: true }
    if (!(el instanceof HTMLSelectElement)) return { error: 'is not a select element' }
    if (this.disabled(el)) return { disabled: true }
    const options = [...el.options]
    let chosen = options.filter((o) => o.label === value)
    if (chosen.length === 0) chosen = options.filter((o) => o.value === value)
    if (chosen.length === 0) return { missing: true }
    if (!el.multiple) chosen = chosen.slice(0, 1)
    for (const o of options) o.selected = chosen.includes(o)
    el.dispatchEvent(new Event('input', { bubbles: true, composed: true }))
    el.dispatchEvent(new Event('change', { bubbles: true }))
    return {}
  },

  /** A file input's kind for an upload: 'single', 'multiple', or why it cannot take files. */
  fileInput(el) {
    if (!(el instanceof HTMLInputElement) || el.type !== 'file') return { error: 'is not a file input' }
    if (this.disabled(el)) return { disabled: true }
    return { multiple: el.multiple }
  },

  /** Scrolls an element into view. */
  scrollTo(attr, ref) {
    const el = this.find(attr, ref)
    if (!el) return { gone: true }
    this.reveal(el)
    return {}
  },

  /** The element's box in page pixels, after scrolling it into view; null when it has none. */
  frame(attr, ref) {
    const el = this.find(attr, ref)
    if (!el) return { gone: true }
    this.reveal(el)
    const r = el.getBoundingClientRect()
    return { x: r.x + scrollX, y: r.y + scrollY, width: r.width, height: r.height }
  },

  /** Is this text on the page, visible (case and spacing ignored), also inside open shadow roots? */
  hasText(value) {
    const norm = (s) => s.replace(/\s+/g, ' ').trim().toLowerCase()
    const want = norm(value)
    if (document.body && norm(document.body.innerText).includes(want)) return true
    const search = (root) => {
      for (const el of root.querySelectorAll('*')) {
        if (!el.shadowRoot) continue
        for (const child of el.shadowRoot.children) {
          if (norm(child.innerText ?? child.textContent ?? '').includes(want)) return true
        }
        if (search(el.shadowRoot)) return true
      }
      return false
    }
    return search(document)
  },

  /** Scrolls the page: up, down (most of a screen), top or bottom. */
  scrollPage(where) {
    if (where === 'top' || where === 'bottom') window.scrollTo(0, where === 'top' ? 0 : document.documentElement.scrollHeight)
    else window.scrollBy(0, (where === 'up' ? -0.8 : 0.8) * window.innerHeight)
  },

  /** The viewport and how far it is scrolled. */
  viewport() {
    return { x: scrollX, y: scrollY, width: innerWidth, height: innerHeight }
  },

  /** Local storage of this page's origin, carried when an in-memory browser restarts. */
  storage() {
    try {
      return { origin: location.origin, items: Object.entries(localStorage) }
    } catch {
      return { origin: location.origin, items: [] }
    }
  },
})
