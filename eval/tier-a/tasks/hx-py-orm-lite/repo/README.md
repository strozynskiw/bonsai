# ormlite

A deliberately small query builder over the standard library `sqlite3` module.

```python
from ormlite import Database, Field, Model


class User(Model):
    __tablename__ = "users"
    id = Field("integer", primary_key=True)
    name = Field("text")
    age = Field("integer")


db = Database()
db.create_table(User)
db.insert(User(name="alpha", age=30))

query = db.query(User).where(User.age >= 30)
rows = query.all()
```

- `ormlite.fields` — column descriptors; comparing one builds a `Condition`.
- `ormlite.model` — `Model` metaclass, metadata and row hydration.
- `ormlite.builder` — the immutable `Query` chain (`where`, `all`, `first`, `count`).
- `ormlite.compiler` — turns a `Query` into SQL text plus bound parameters.
- `ormlite.executor` — `Database`: DDL, inserts and running compiled queries.

## Tests

```sh
python3 -m unittest discover -s tests -q
```
