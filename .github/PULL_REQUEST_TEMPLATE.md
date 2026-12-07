<!-- Описание сборки и тестов: [CONTRIBUTING.md](../CONTRIBUTING.md) -->

## Что и зачем

<!-- Одна–две строки: что меняется и какую задачу решает. -->

## Проверки

- [ ] Ядро: `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` (из `core/`)
- [ ] Интерфейс: `npm run typecheck`, `npm run lint`, `npm test` (из `ui/`)
- [ ] Если менялся протокол: `ui/src/shared/generated/protocol.ts` закоммичен вместе с изменением
