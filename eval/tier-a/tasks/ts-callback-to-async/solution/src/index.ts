import { getUser, getUsers } from './client.ts';

async function main(): Promise<void> {
  try {
    const user = await getUser(1);
    console.log(`fetched ${user.name}`);
    const users = await getUsers([3, 1]);
    console.log(users.map((u) => u.name).join(', '));
  } catch (err) {
    console.error((err as Error).message);
  }
}

void main();
