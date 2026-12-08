<div align="center">

<img src="docs/media/cover.jpg" alt="Gravecord — Native Discord Client with Built-in Proxy" width="100%">

# Gravecord (Proxy Edition)

**Нативный клиент Discord для Windows на Rust (GPUI) со встроенным SOCKS5 / HTTP-прокси и автообновлениями.**<br>
Без Electron и браузерного движка в интерфейсе, без DLL-инжекторов (Droute / MinHook) и со всеми 328 встроенными плагинами Vencord и Equicord.

<a href="https://github.com/Dmitry-Abalin/gravecord/releases/latest"><img src="https://img.shields.io/badge/Download%20for%20Windows-5865F2?style=for-the-badge&logo=windows&logoColor=white" alt="Download Gravecord for Windows"></a>

![Release](https://img.shields.io/github/v/release/Dmitry-Abalin/gravecord?style=flat-square&label=release&color=5865F2)
![Downloads](https://img.shields.io/github/downloads/Dmitry-Abalin/gravecord/total?style=flat-square&color=2b2b2b)
![Platform](https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-2b2b2b?style=flat-square)
![Built with](https://img.shields.io/badge/Rust%20%2B%20GPUI-2b2b2b?style=flat-square&logo=rust&logoColor=white)
![License](https://img.shields.io/badge/license-GPL--3.0--or--later-2b2b2b?style=flat-square)

**[Что нового в форке](#что-добавлено-в-этом-форке) · [Установка](#установка) · [Настройка прокси](#настройка-прокси) · [Возможности Gravecord](#базовые-возможности-gravecord) · [Автообновления](#автообновления-и-синхронизация-с-апстримом) · [Сборка](#сборка-из-исходников) · [Лицензия](#апстрим-и-лицензия)**

</div>

> [!WARNING]
> Gravecord — неофициальный клиент Discord. Использование сторонних клиентов противоречит условиям обслуживания Discord; вы используете его на свой страх и риск.

---

## Что добавлено в этом форке

Этот репозиторий — форк [LoreanXavier/gravecord](https://github.com/LoreanXavier/gravecord) с нативной поддержкой прокси прямо в сетевом стеке клиента:

- **Нативный TCP и UDP прокси (`SOCKS5h` + `HTTP CONNECT`)**:
  - **TCP** (REST API, авторизация, Gateway WebSocket, загрузка медиа и CDN, вебхуки, встроенный апдейтер) работает через `socks5h://` (DNS резолвится на стороне прокси) или `http://`, с поддержкой логина и пароля.
  - **UDP** (голосовые каналы и демонстрация экрана Go Live) использует собственный безопасный клиент **SOCKS5 `UDP ASSOCIATE`** (`RFC 1928` / `RFC 1929`, `No-Auth` и `Username/Password`).
  - **WebView2** (капча при входе, встроенные плееры и Activities) также автоматически получает активный прокси через `--proxy-server`.
- **Автопереподключение и устойчивость**:
  - Отслеживание обрыва управляющего TCP-соединения SOCKS5 (`control_closed()`) с автоматическим переподключением голоса и стрима после перезапуска прокси.
  - Опциональный **авто-фоллбэк на прямое соединение (`Fallback to direct`)**: если локальный прокси выключен или недоступен, клиент автоматически переходит на прямой маршрут (удобно при использовании Zapret и аналогичных инструментов).
- **Удобный UI без перезапуска клиента**:
  - Кнопка **Proxy** прямо на экране входа и полноценный раздел **Settings → Proxy**.
  - Применение настроек на лету (HTTP-пулы, Gateway, голос и WebView2 переключаются без рестарта приложения).
  - Встроенная кнопка проверки соединения (**TCP + UDP self-test**).
- **Редактор тем BetterDiscord / Vencord (`Settings → Themes`) и QuickCSS**:
  - Загрузка `.theme.css` с диска или по HTTPS URL (включая `@import`, `var()`, `calc()`, `color-mix()` и переменные ClearVision V7) с переводом на нативные токены `dc_tokens`.
  - Поддержка обоев темы (`--background-image`) и встроенный многострочный редактор **QuickCSS**.
- **Подписанные релизы и автосинхронизация с апстримом**:
  - Встроенный апдейтер проверяет релизы этого форка и верифицирует установщик собственной Ed25519-подписью.
  - Ежедневный GitHub Actions workflow автоматически подтягивает новые релизы `LoreanXavier/gravecord`, накладывает патчи прокси и собирает свежую версию `<tag>-proxy`.

---

## Установка

Скачайте нужный вариант со страницы [**Releases**](https://github.com/Dmitry-Abalin/gravecord/releases/latest):

1. **Установщик (`gravecord-setup.exe`)** — стандартная установка на Windows с автоматическим обновлением и проверкой Ed25519-подписи.
2. **Портативная версия (`gravecord-portable.zip`)** — распакуйте архив в любую папку и запускайте `gravecord.exe` (рядом должна лежать папка `app`). Идеально, чтобы делиться готовой сборкой без установки.

---

## Настройка прокси

Клиент совместим с любым локальным или удалённым **SOCKS5** / **HTTP** прокси (например, **v2rayN**, **NekoBox**, **Clash Verge**, **sing-box** на `127.0.0.1:<порт>`):

1. Откройте **Proxy** на экране входа (или **Settings → Proxy** после входа).
2. Включите **Enable Proxy**, выберите схему **SOCKS5** (рекомендуется, поддерживает и голос/Go Live по UDP) или **HTTP** (только TCP).
3. Укажите хост и порт (например, `127.0.0.1` и `20808`), при необходимости логин и пароль.
4. Нажмите **Test Connection** — проверятся оба канала (**TCP** и **UDP ASSOCIATE**).
5. Нажмите **Save & Apply** — настройки сохранятся и применятся сразу.

> [!TIP]
> Для работы голосовых каналов и Go Live через SOCKS5 ваш прокси-клиент должен разрешать **UDP forwarding**.

---

## Базовые возможности Gravecord

- **Нативный Rust + GPUI**: один нативный исполняемый файл без Electron, Chromium и Node.js в основном интерфейсе, минимальное потребление оперативной памяти и мгновенный старт.
- **Полный интерфейс Discord**: чаты, серверы, ЛС, профили, быстрый переключатель (`Ctrl+K`), пикеры эмодзи/стикеров/GIF, светлая, тёмная и Midnight темы.
- **Голос, видео и Go Live**: E2EE-шифрование звонков (**DAVE**), аппаратное кодирование/декодирование H.264 через D3D11 NV12, шумоподавление и эхоподавление.
- **328 встроенных плагинов**: плагины Vencord и Equicord, переписанные на Rust и скомпилированные внутрь клиента (все выключены по умолчанию).
- **Spotify Listen Along**: синхронное прослушивание со встроенной панелью управления.

---

## Автообновления и синхронизация с апстримом

- **Синхронизация (`.github/workflows/upstream-sync.yml`)**: каждый день в `06:00 UTC` (и вручную через `workflow_dispatch`) проверяет новые теги `v*` в `LoreanXavier/gravecord`, мержит их в `main`, обновляет `.upstream-version`, ставит тег `<версия>-proxy` и запускает сборку.
- **Сборка релиза (`.github/workflows/release.yml`)**: автоматически собирает `gravecord-setup.exe` (статический CRT, подпись Ed25519 через `GRAVECORD_RELEASE_SEED`) и `gravecord-portable.zip` на Windows-раннере GitHub Actions и публикует их в Releases.

---

## Сборка из исходников

Требования: Windows 10/11 x64, Rust, Visual Studio Build Tools (MSVC + Windows SDK), LLVM (`LIBCLANG_PATH`), NASM и Git.

```powershell
git clone https://github.com/Dmitry-Abalin/gravecord.git
cd gravecord

git clone https://github.com/zed-industries/zed vendor/zed
git -C vendor/zed checkout b5cd310b3b54dfc659fcc06453e6358843dfe216
git -C vendor/zed apply ..\..\patches\gpui.patch

cargo xtask package
```

Собранные файлы (`gravecord-setup.exe`, `gravecord.exe` и папка `app`) появятся в соседнем каталоге `../gravecord-dist`.

---

## Апстрим и лицензия

- Оригинальный проект: [**LoreanXavier/gravecord**](https://github.com/LoreanXavier/gravecord) — вся базовая архитектура клиента, GPUI-рендер, голосовой стек и 328 плагинов созданы автором апстрима.
- Лицензия: **GPL-3.0-or-later** (см. [LICENSE](LICENSE)).
