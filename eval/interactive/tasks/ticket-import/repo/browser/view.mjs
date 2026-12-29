export function render(report) {
  return '<ol>' + report.tickets.map(ticket =>
    '<li>' + ticket.id + ' ' + ticket.title + '</li>').join('') + '</ol>';
}
