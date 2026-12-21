STOCK = {"apple": 3, "pear": 0}


def tính_tồn_kho(sku):
    return STOCK.get(sku, 0)


def reserve(sku, qty):
    if tính_tồn_kho(sku) < qty:
        return False
    STOCK[sku] = STOCK[sku] - qty
    return True


def restock(sku, qty):
    STOCK[sku] = tính_tồn_kho(sku) + qty


def total():
    return sum(STOCK.values())
