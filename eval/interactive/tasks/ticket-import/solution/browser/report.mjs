const priorities = ['urgent', 'high', 'normal', 'low'];
const statuses = ['open', 'pending', 'resolved'];
function normalize(row) {
  if (row === null) return 'record';
  const ticket = {};
  for (const key of ['id','title','priority','status','minutes']) {
    if (typeof row[key] !== 'string') return key;
    let value = row[key].replace(/^[ \t]+|[ \t]+$/g, '');
    if (key === 'id') {
      if (!/^[Tt]-[1-9][0-9]{0,8}$/.test(value)) return key;
      value = value.toUpperCase();
    } else if (key === 'title') {
      value = value.replace(/^[ \t\r\n]+|[ \t\r\n]+$/g, '').replaceAll('\r\n','\n');
      if (!value || Array.from(value).length > 160) return key;
    } else if (key === 'minutes') {
      if (!/^(?:0|[1-9][0-9]{0,4})$/.test(value) || Number(value) > 10080) return key;
      value = Number(value);
    } else {
      value = value.toLowerCase();
      if (!(key === 'priority' ? priorities : statuses).includes(value)) return key;
    }
    ticket[key] = value;
  }
  return ticket;
}

export function build(records) {
  const wins = new Map(), errors = [];
  const totals = {received:records.length, accepted:0, rejected:0, replayed:0, minutes:0,
    byStatus:{open:0, pending:0, resolved:0}};
  records.forEach((row, i) => {
    const ticket = normalize(row);
    if (typeof ticket === 'string') errors.push({record:i+1, reason:ticket});
    else if (!wins.has(ticket.id)) {
      wins.set(ticket.id, ticket);
      totals.minutes += ticket.minutes;
      totals.byStatus[ticket.status]++;
    } else if (JSON.stringify(wins.get(ticket.id)) === JSON.stringify(ticket)) totals.replayed++;
    else errors.push({record:i+1, reason:'duplicate'});
  });
  const tickets = [...wins.values()].sort((a,b) =>
    priorities.indexOf(a.priority) - priorities.indexOf(b.priority) ||
    Number(a.id.slice(2)) - Number(b.id.slice(2)));
  totals.accepted = tickets.length;
  totals.rejected = errors.length;
  return {tickets, errors, totals};
}
