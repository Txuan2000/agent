import re


def slugify(s: str) -> str:
    return re.sub(r"[^a-z0-9]+", "-", s.lower()).strip("-")


def word_count(s: str) -> int:
    return len(s.split())
