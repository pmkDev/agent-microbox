"""Counts the words of a text in a database."""

import sqlite3


def count(text: str) -> dict[str, int]:
    with sqlite3.connect(":memory:") as db:
        db.execute("create table words (word text)")
        db.executemany("insert into words values (?)", [(word,) for word in text.split()])
        return dict(db.execute("select word, count(*) from words group by word"))
