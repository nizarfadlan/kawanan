.PHONY: build test lint web demo dev-db docker

build:
	cargo build --release

test:
	cargo test --workspace

lint:
	cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings

web:
	cd web && bun install && bun run build

demo:
	cargo run --release -p kawanan -- demo

dev-db:
	docker compose up -d db

docker:
	docker compose up -d --build
