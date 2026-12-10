// Bale exposes the latest message and unread count in the chat list even
// when browser notifications have not been enabled. Never open a dialog.
function collectBalePreviews(nativeItems) {
  const first = document.querySelector('[data-dialog-key] .dialog-item-content');
  const scroller = first?.closest('[data-testid="virtuoso-scroller"]');
  if (!scroller || scroller.scrollTop > 1) {
    delete window.__notifigatorBaleList;
    return [];
  }

  const rows = new Map();
  for (const row of scroller.querySelectorAll('[data-dialog-key]')) {
    const content = row.querySelector('.dialog-item-content');
    const preview = content?.querySelector('[title] [dir]') || content?.querySelector('[title][dir]');
    const line = preview?.closest('[title]');
    const lastChild = line?.lastElementChild;
    const badge = lastChild && !lastChild.contains(preview) && !preview.contains(lastChild)
      ? lastChild : line?.nextElementSibling;
    const digits = badge && !badge.contains(preview)
      ? badge.textContent.trim().replace(/[۰-۹]/g, c => String(c.charCodeAt(0) - 0x6f0))
          .replace(/[٠-٩]/g, c => String(c.charCodeAt(0) - 0x660))
      : '';
    rows.set(row.getAttribute('data-dialog-key'), {
      title: content?.querySelector('bdi')?.textContent.trim(),
      body: line?.title.trim() || preview?.textContent.trim(),
      count: /^\d+$/.test(digits) ? Number(digits) : 0
    });
  }

  const previous = window.__notifigatorBaleList;
  window.__notifigatorBaleList = { scroller, rows };
  if (previous?.scroller !== scroller) return [];

  // A virtual list may add older rows at its lower edge. Only consider
  // unfamiliar rows above a dialog present in both consecutive samples.
  const events = [];
  let overlapBelow = false;
  for (const [key, row] of Array.from(rows).reverse()) {
    const old = previous.rows.get(key);
    const changed = old
      ? row.count > old.count || (row.count === old.count && row.body !== old.body)
      : overlapBelow;
    overlapBelow ||= !!old;
    if (!row.count || !row.title || !row.body) continue;
    if (nativeItems.some(item => item.title === row.title && item.body === row.body)) continue;
    // The unread badge and preview can change in different renders. Wait
    // for the pending preview to survive one poll before publishing it.
    if (changed) {
      row.pending = true;
      continue;
    }
    if (!old?.pending || row.count !== old.count) continue;
    events.push({title: row.title, body: row.body, tag: key, ts: Date.now()});
  }
  return events.reverse();
}
