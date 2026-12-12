import users


def names(ids):
    return [users.get_user(i)["name"] for i in ids]
