* The CLI supplies the current read-only table with --table.
LOCAL physical, visible
physical = RECCOUNT()
SET DELETED ON
COUNT TO visible

? "physical", physical
? "visible", visible
? "fields", FCOUNT()
? "code page", CPDBF()
?
