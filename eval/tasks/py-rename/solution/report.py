import users


def names(ids):
    return [users.fetch_user(i)["name"] for i in ids]
