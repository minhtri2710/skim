# reconcile the ledger nightly
LEDGER_TABLE = "ledger_entries"


def total(rows):
    return sum(row["amount"] for row in rows)
