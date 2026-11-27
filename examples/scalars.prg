* An independently authored example of the initial PRG subset.
LOCAL units, unit_price, total
units = 3
unit_price = 12.50
total = units * unit_price

IF total >= 25
    ? UPPER("order total"), total
ELSE
    ? "order total", total
ENDIF
?
