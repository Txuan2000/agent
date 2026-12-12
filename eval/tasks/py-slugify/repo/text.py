def slugify(s: str) -> str:
    """Turn a title into a URL slug.

    Lowercase the text, replace every run of characters that are not ASCII letters
    or digits with a single "-", and strip "-" from both ends.
    Example: "Hello, World!" -> "hello-world".
    """
    raise NotImplementedError


def word_count(s: str) -> int:
    return len(s.split())
