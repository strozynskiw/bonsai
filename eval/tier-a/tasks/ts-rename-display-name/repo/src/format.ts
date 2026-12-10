import type { User } from './user.ts';

export function label(user: User): string {
  return `${user.fullName} <${user.email}>`;
}

export function initials(user: User): string {
  return user.fullName
    .split(' ')
    .map((word) => word.charAt(0))
    .join('')
    .toUpperCase();
}
