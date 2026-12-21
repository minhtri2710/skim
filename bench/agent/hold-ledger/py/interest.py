TASA_BASE = 0.02


def calcular_interés(saldo, meses):
    return saldo * TASA_BASE * meses / 12


def aplicar_interés(cuenta, meses):
    cuenta["saldo"] += calcular_interés(cuenta["saldo"], meses)
    return cuenta


def record(cuenta):
    print(cuenta["saldo"])
