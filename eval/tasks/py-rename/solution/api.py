from users import fetch_user


def handler(user_id):
    return fetch_user(user_id)
