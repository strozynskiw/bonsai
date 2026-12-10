import { User } from './user.ts';
import { save, displayNameFor } from './repository.ts';
import { label, initials } from './format.ts';

const user = new User(1, 'Ada Lovelace', 'ada@example.com');
save(user);
console.log(displayNameFor(1));
console.log(label(user));
console.log(initials(user));
