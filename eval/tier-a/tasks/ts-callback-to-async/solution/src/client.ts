import { lookupUser, type User } from './data.ts';

export async function getUser(id: number): Promise<User> {
  return lookupUser(id);
}

export async function getUsers(ids: number[]): Promise<User[]> {
  return Promise.all(ids.map((id) => getUser(id)));
}
