import { getUser, getUsers } from './client.ts';

getUser(1, (err, user) => {
  if (err) {
    console.error(err.message);
  } else {
    console.log(`fetched ${user!.name}`);
  }
});

getUsers([3, 1], (err, users) => {
  if (err) {
    console.error(err.message);
  } else {
    console.log(users!.map((u) => u.name).join(', '));
  }
});
