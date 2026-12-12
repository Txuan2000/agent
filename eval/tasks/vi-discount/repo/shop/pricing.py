TAX_RATE = 0.1


def apply_discount(price, percent):
    return price * (100 - percent) / 100


def with_tax(price):
    return price * (1 + TAX_RATE)
