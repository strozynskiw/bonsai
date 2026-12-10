"""Turn a list of order rows into CSV using exporter."""

from exporter import export_csv


def orders_to_csv(orders, headers=None):
    return export_csv(orders, headers=headers)

