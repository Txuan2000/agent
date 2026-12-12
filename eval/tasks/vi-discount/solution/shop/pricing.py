TAX_RATE = 0.1


def apply_discount(price, percent):
    if percent < 0 or percent > 100:
        raise ValueError(f"percent must be between 0 and 100, got {percent}")
    return price * (100 - percent) / 100


def with_tax(price):
    return price * (1 + TAX_RATE)
