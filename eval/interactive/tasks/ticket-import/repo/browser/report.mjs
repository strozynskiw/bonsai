export function build(records) {
  const tickets = records.map(row => ({...row, minutes: Number(row.minutes)}));
  return {tickets, errors: [], totals: {
    received: tickets.length, accepted: tickets.length, rejected: 0, replayed: 0,
    minutes: tickets.reduce((n, ticket) => n + ticket.minutes, 0),
    byStatus: {open: tickets.length, pending: 0, resolved: 0}
  }};
}
