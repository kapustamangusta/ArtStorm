# ArtStorm 0.1

Нативный редактор кода для Windows и Ubuntu LTS на x86-64. Откройте файл или папку из окна либо передайте путь при запуске.

```sh
cargo run --locked -- /path/to/project
```

| Клавиши | Действие |
| --- | --- |
| Ctrl+O / Ctrl+Shift+O | Открыть файл / папку |
| Ctrl+P | Поиск файла по имени. Введите часть пути с `/`, чтобы искать по всему относительному пути |
| Ctrl+Tab / Ctrl+Shift+Tab | Следующая или предыдущая вкладка |
| Ctrl+S / Ctrl+W | Сохранить файл / закрыть вкладку |
| Ctrl+Z / Ctrl+Y | Отменить / повторить правку |
| F5 | Перечитать дерево файлов |
| Ctrl+Space / F12 | Дополнение / переход к определению в Rust |
| Ctrl+Shift+M | Диагностика текущего файла |
| Ctrl+= / Ctrl+- / Ctrl+0 | Размер шрифта |
| Ctrl+Shift+T | Светлая или тёмная тема |

Для диагностики, дополнения и перехода к определению нужен `rust-analyzer` в PATH. Можно задать полный путь через переменную окружения `ARTSTORM_RUST_ANALYZER`. Подсветка Rust работает сразу. Редактор сохраняет UTF-8, BOM и формат LF или CRLF. Если окончания строк смешаны, при сохранении используется преобладающий формат. При конфликте с файлом на диске редактор предлагает отменить сохранение или записать текущую версию.

## Сборка и пакеты

На Windows установите Rust stable для MSVC, Visual Studio Build Tools с поддержкой C++ и Windows SDK. Для установщика нужен NSIS 3.

```powershell
cargo test --workspace --locked
$env:RUSTFLAGS = '-C target-feature=+crt-static'
cargo build --release --locked
./packaging/windows.ps1
```

На Ubuntu 24.04 установите Rust stable и системные библиотеки.

```sh
sudo apt-get install build-essential clang libclang-dev pkg-config dpkg-dev \
  libfontconfig1-dev libfreetype6-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libwayland-dev wayland-protocols libx11-xcb-dev libxcb1-dev libxcb-render0-dev \
  libxcb-shape0-dev libxcb-xfixes0-dev libvulkan-dev mesa-vulkan-drivers \
  libegl1-mesa-dev libgl-dev
cargo test --workspace --locked
cargo build --release --locked
bash packaging/ubuntu.sh
```

Готовые пакеты находятся в `dist/`. GitHub Actions собирает пакеты и проверяет установку и удаление для обеих ОС. Бэкенды Wayland и X11 включены при сборке Linux.

## Приёмочный сценарий

Откройте Rust-проект и найдите файл через Ctrl+P. Вставьте строку с кириллицей и эмодзи, выделите её с клавиатуры, отмените вставку, внесите новую правку и сохраните. Проверьте правку после повторного открытия. В Rust-файле проверьте подсветку, дополнение через Ctrl+Space, переход к определению через F12 и вывод ошибок. Для Ubuntu повторите сценарий в сессиях Wayland и X11.

`artstorm --measure-open FILE` измеряет время чтения и создания текстового буфера. При запуске из терминала с переменной окружения `ARTSTORM_TRACE_INPUT=1` редактор выводит время от обработки ввода до отрисовки текста в stderr. Для сравнения результатов фиксируйте размер файла, ОС и режим сборки.

Сборка release прочитала тестовый UTF-8-файл из 400 000 строк с кириллицей и эмодзи (18,8 МБ) и создала буфер за 38 мс на Windows и 35 мс на Ubuntu 24.04 по медиане пяти запусков. В той же сборке на Ubuntu под X11 медиана от ввода символа до отрисовки текста составила 7,1 мс по пяти правкам.
