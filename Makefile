SUBDIRS := $(patsubst %/Makefile,%,$(wildcard */Makefile))

.PHONY: install $(SUBDIRS)

install: $(SUBDIRS)

$(SUBDIRS):
	$(MAKE) -C $@ install
