TARGET := armv5te-unknown-linux-musleabi
CARGO_FLAGS := --offline --target $(TARGET)

.PHONY: all build clean

all: build

build:
	cargo build --release $(CARGO_FLAGS)
	@ls -lh target/$(TARGET)/release/ix2-statusd

clean:
	cargo clean
