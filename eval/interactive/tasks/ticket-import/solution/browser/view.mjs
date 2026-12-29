const entities = {'&':'&amp;', '<':'&lt;', '>':'&gt;', '"':'&quot;', "'":'&#39;'};
const escaped = text => text.replace(/[&<>"']/g, ch => entities[ch]);

export function render({tickets, errors, totals}) {
  const summary = totals.accepted + ' accepted, ' + totals.rejected + ' rejected, ' +
    totals.replayed + ' replayed, ' + totals.minutes + ' min';
  const items = tickets.map(t => '<li>' + t.id + ' (' + t.priority + ', ' + t.status + ', ' +
    t.minutes + ' min) ' + escaped(t.title) + '</li>').join('');
  const issues = errors.map(e => '<li>Row ' + e.record + ': ' + e.reason + '</li>').join('');
  return '<p>' + summary + '</p><ol>' + items + '</ol><ul>' + issues + '</ul>';
}
