"""Model definitions shared by the visible tests."""

from ormlite import Field, Model


class User(Model):
    __tablename__ = "users"

    id = Field("integer", primary_key=True)
    name = Field("text")
    email = Field("text")
    age = Field("integer")
    active = Field("boolean", default=True)


class Project(Model):
    __tablename__ = "projects"

    id = Field("integer", primary_key=True)
    title = Field("text")
    owner = Field("text")


def seed(database):
    """Create the users table and return the inserted rows in id order."""
    database.create_table(User)
    rows = [
        User(name="delta", email="delta@example.com", age=41, active=True),
        User(name="alpha", email="alpha@example.com", age=29, active=False),
        User(name="charlie", email="charlie@example.com", age=35, active=True),
        User(name="bravo", email="bravo@example.com", age=29, active=True),
    ]
    database.insert_many(rows)
    return rows
