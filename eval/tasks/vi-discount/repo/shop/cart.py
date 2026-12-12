from shop.pricing import apply_discount, with_tax


def total(items, percent=0):
    subtotal = sum(price * qty for price, qty in items)
    return with_tax(apply_discount(subtotal, percent))
