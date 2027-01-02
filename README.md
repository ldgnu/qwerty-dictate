# qwerty-dictate

Dictado offline en tiempo real para Linux Wayland, escrito en Rust sobre
[TinyASR](https://github.com/dkaraush/tinyasr) (licencia Apache-2.0, modelos de
[TelegramMessenger/TinyASR](https://huggingface.co/TelegramMessenger/TinyASR)).

Usa modelos int4 chicos (~43 MB en disco para el pack `en-es-it-pt` + VAD +
detector de idioma + puntuación), no necesita GPU ni red después de bajar los
modelos, y mientras dictás cambia automáticamente el headset Bluetooth al perfil
HFP para usar su micrófono; al terminar (o cancelar, fallar, expirar o recibir
una señal) restaura siempre el perfil de mejor calidad (A2DP), los
defaults de PipeWire/Pulse y los sink-inputs que estaban sonando por el
headset.

Es la alternativa liviana offline a Hex (Parakeet v3, ~739 MB, Vulkan): no
hay UI ni daemon persistente, solo un binario y un worker efímero por sesión.

## Requisitos

- Linux con Wayland y PipeWire o PulseAudio: `pactl`, `parec` (o `pw-record`
  como fallback).
- `wtype` para pegar escribiendo y `wl-copy` para los modos de portapapeles.
- `curl` y `gzip` para descargar y descomprimir modelos.
- `notify-send` (libnotify, opcional) para los avisos de escritorio; si falta o
  no hay DBus, se ignora silenciosamente.
- Para `ptt` / `hex-ptt` (push-to-talk): usuario en el grupo `input` para leer
  `/dev/input/event*` en modo solo lectura (sin `EVIOCGRAB`, no bloquea el
  teclado). El parseo asume Linux de 64 bits (`struct input_event` de 24 bytes).
- Rust con edition 2024 (`rust-version = "1.88"`, 1.88+) para compilar.

## Instalación

```sh
cargo build --release
mkdir -p ~/.local/bin
cp target/release/qwerty-dictate ~/.local/bin/qwerty-dictate
qwerty-dictate model download
qwerty-dictate model status
```

`qwerty-dictate` se compila contra `tinyasr` pinneado en `Cargo.toml` (sin
otras dependencias externas). Los modelos se descargan a
`~/.local/share/qwerty-dictate/models/` (o `XDG_DATA_HOME`) y se verifican por
tamaño exacto con `model status`. **No se versionan en git.**

La primera ejecución crea la config por defecto en
`~/.config/qwerty-dictate/config.json` si no existe.

## Uso y atajos

```sh
qwerty-dictate [--config <archivo>] <comando> [opciones]
```

| Comando | Qué hace |
|---|---|
| `start` | Arranca una sesión de dictado en segundo plano (spawnea el worker y espera a que escriba `session.json`). |
| `stop` | Finaliza la sesión, pega el texto final y restaura el audio Bluetooth. |
| `toggle` | `start` si no hay sesión activa; `stop` si la hay. |
| `ptt` | Push-to-talk: inicia la sesión (si ya hay una activa sale 0 sin tocar nada, para tolerar key-repeat) y espera la release de `Meta` o `Space` leyendo `/dev/input/event*`; al soltar ejecuta `stop` y sale. Si la sesión termina sola (p. ej. `max_seconds` o `cancel`), sale 0; si recibe `SIGINT`/`SIGTERM` cancela la sesión. |
| `cancel` | Cancela la sesión, descarta el texto y restaura el audio Bluetooth. |
| `status [--json]` | Muestra estado (`idle`/`running`/`stale`), pid, modelo, fuente, card/perfil Bluetooth actual y original, idioma y archivo de partial. |
| `transcribe <wav> [--paste]` | Transcribe un WAV 16 kHz (mono o estéreo, PCM 16-bit o float32) e imprime el texto; `--paste` además lo inserta con el modo de pegado configurado. |
| `model status` | Verifica los cuatro archivos de modelo y sus tamaños; devuelve exit 1 si falta alguno requerido. |
| `model download [--force]` | Descarga y descomprime los modelos (HuggingFace con fallback a GitHub raw); saltea los que ya están válidos salvo `--force`. |
| `--config <path>` / `--config=<path>` | Usa otra config JSON. |
| `--help` / `-h`, `--version` / `-V`, `help`, `version` | Ayuda y versión. |

Atajos instalados en qwertywm:

- `Super+Space` → `qwerty-dictate ptt` (**push-to-talk**): mantené apretado
  `Win+Space` mientras hablás y soltá `Win` o `Space` para terminar; el texto
  final queda en la ventana enfocada y se restaura el perfil Bluetooth.
  Los key-repeat/disparos repetidos del bind no hacen nada mientras la sesión
  está activa (el primer `ptt` es el que espera la release).
- `cancel` manual: `qwerty-dictate cancel` (descarta y restaura; con `live`
  además borra lo tipeado en la ventana).
- `Alt+V` / `Alt+Shift+V` (los binds viejos de `toggle`/`cancel`) **ya no se
  usan** y se quitaron de la config de qwertywm.
- El atajo de layout que estaba en `Super+Space` ahora está en
  `Super+Alt+Space` (`layout toggle fibonacci splith ...`).

Hex sigue disponible en `Alt+Space` / `Alt+Shift+Space` (no choca con
`Super+Space`). Si en `~/.config/qwertywm/config` querés confirmar los binds,
son:

```sh
qwertywmctl bind $mod+space spawn $bin/qwerty-dictate ptt
qwertywmctl bind $mod+$alt+space layout toggle fibonacci splith splitv floating columns stacking tabbed monocle
```

### Hex (`hex-ptt`)

El binario extra `hex-ptt` (instalado en `~/.local/bin/hex-ptt`) ofrece la
misma interfaz push-to-talk para **Hex** (Parakeet) como herramienta de
terminal: el bind de qwertywm usa `Alt+Space` → `hex-ptt` (Hex sigue en
`Alt+Space`; `Alt+Shift+Space` → `hex dictation stop` queda como fallback).
Mantené apretado `Alt` (`LeftAlt`/`RightAlt`) o `Space` y al soltar ejecuta
`hex dictation stop`; si Hex ya está grabando sale 0 sin tocar nada
(key-repeat), si la grabación termina externamente sale 0, y ante
`SIGINT`/`SIGTERM`/`SIGHUP` cancela con `hex dictation cancel`. Requiere Hex
corriendo (misma sesión Gráfica) con `shortcut_mode=hold`,
`labs.live_typing=true` y `labs.live_text=true`: el tipeo en vivo en la ventana
enfocada lo hace Hex (no `hex-ptt`). Si Hex no corre o no hay
`/dev/input/event*` legibles, `hex-ptt` devuelve error claro (exit 1).

## Configuración

`~/.config/qwerty-dictate/config.json` (o `XDG_CONFIG_HOME`). Cualquier campo
omitido toma el default; los campos desconocidos se ignoran.

| Campo | Default | Opciones / notas |
|---|---|---|
| `lang` | `"es"` | Código de idioma del modelo (`es`, `en`, `it`, `pt`, ...) o `"auto"` para detección automática con `tinylid.bin`. |
| `source` | `"auto"` | `auto`, `default` o `bluetooth` (ver abajo). |
| `paste` | `"type"` | `type`, `ctrl-v`, `clipboard` o `none`. |
| `max_seconds` | `120` | Entero > 0. Al superarlo, la sesión finaliza como un `stop` normal y pega el texto. |
| `model` | `"en-es-it-pt"` | Nombre del pack; usa `<model>.tzf` del directorio de modelos. |
| `beam` | `null` | Entero > 0; si es `null`, usa el beam default de TinyASR. |
| `models_dir` | `null` | Directorio de modelos; si es `null`, `~/.local/share/qwerty-dictate/models/`. |
| `partial_file` | `null` | Archivo de parciales; si es `null`, `~/.local/state/qwerty-dictate/partial.txt`. |
| `threads` | `null` | Entero > 0 para fijar hilos de inferencia; si es `null`, decide TinyASR. |
| `notify` | `true` | `true`/`false`. Activa notificaciones de escritorio best-effort con `notify-send` (inicio, fin/cancelación y error); con `false` no se envía ninguna. |
| `live` | `false` | `true`/`false`. Tipeo en vivo en la ventana enfocada usando los parciales de TinyASR (solo aplica con `paste: "type"`; con otro modo se ignora y se registra en `worker.log`). Ver "Tipeo en vivo". |

Con `notify: true`, el worker avisa por notificación de escritorio cuando ya
empezó la captura ("Dictando" / "Hablá ahora. Soltá Super+Space para
terminar."), al terminar con `stop`/`toggle`/`max_seconds` ("Dictado listo" +
resumen corto del texto o "Sin texto reconocido."), al cancelar ("Dictado
cancelado.") y ante un error de modelos, Bluetooth, captura o pegado. El envío
es best-effort: usa `notify-send -a qwerty-dictate -t 2500`, silencia
stdout/stderr, no falla si el binario no está o no hay DBus y no bloquea más de
~1 s.

Modo de fuente:

- **`auto`**: si hay una card Bluetooth conectada y su perfil activo es
  `a2dp-sink*`, guarda el estado, cambia a HFP y captura del micrófono del
  headset (`bluez_input.*`). Si la card ya está en HFP, usa esa fuente sin
  cambiar el perfil. Si no hay card Bluetooth conectada (o no está en A2DP ni
  HFP), usa el micrófono default sin tocar perfiles.
- **`default`**: usa siempre el micrófono default del sistema; no toca la card
  Bluetooth.
- **`bluetooth`**: exige una card Bluetooth conectada; si no está en HFP cambia
  al mejor perfil HFP disponible y falla si no hay ninguno con micrófono.

Idioma `auto`: se acumulan los primeros 2 segundos de audio (32.000 muestras a
16 kHz), se detecta el idioma con `tinylid.bin` + `silero_vad.onnx` entre los
idiomas del modelo y se crea la sesión ASR; si `tinylid` no está o falla, cae a
`es`. Los parciales empiezan a salir cuando termina esa detección. En
`transcribe`, `lang: "auto"` detecta sobre el WAV completo.

`tinypar.tpar` (puntuación/mayúsculas) se usa automáticamente si está presente.

## Cómo funciona el cambio de códec Bluetooth

El cambio lo maneja `qwerty-dictate` explícitamente con `pactl` (no depende del
autoswitch de WirePlumber):

1. Lista las cards (`pactl list cards`, parser tolerante a salida en inglés o
   español) y ubica la card `bluez_card.*` conectada.
2. Antes de tocar nada, guarda en `~/.local/state/qwerty-dictate/session.json`:
   perfil activo (por ejemplo `a2dp-sink` con AAC), perfil destino, default
   sink, default source y los sink-inputs que estaban ruteados al
   `bluez_output.*` de esa card.
3. Elige el perfil HFP: prefiere `headset-head-unit-msbc`, después
   `headset-head-unit-cvsd`, después `headset-head-unit` o cualquier perfil
   `headset*` disponible con fuente. En el JBL TOUR ONE M2
   (`bluez_card.00_A4_1C_50_E9_99`) el firmware solo ofrece
   `headset-head-unit` con codec CVSD.
4. Ejecuta `pactl set-card-profile <card> <perfil-hfp>` y espera hasta ~5 s
   a que aparezca la fuente `bluez_input.<MAC>`
   (ignora `.monitor`). Si no aparece, hace rollback inmediato del perfil y los
   defaults y devuelve error.
5. Captura con `parec --device=<source> --format=float32le --rate=16000
   --channels=1 --latency-msec=100 --raw` (los flags `--latency-msec=100
   --raw` son necesarios en PipeWire para streaming sin buffering raro); si
   `parec` no puede lanzarse (por ejemplo, no está instalado), usa `pw-record`
   con los equivalentes. Si `parec` arranca y muere durante la captura, no se
   prueba `pw-record`: el worker detecta el EOF del pipe, sale del loop,
   restaura el audio Bluetooth y termina.
6. Al `stop`, `cancel`, error del worker, panic, timeout de `max_seconds` o
   señales (`SIGHUP`/`SIGINT`/`SIGUSR1`/`SIGTERM`) se llama a la restauración
   **siempre**, antes de pegar el texto: vuelve al perfil original, espera a
   que reaparezca el sink A2DP (hasta 5 s), restaura default sink/source y
   mueve de vuelta los sink-inputs guardados. Es idempotente (`restored` en
   `session.json`).

Si el proceso muere de golpe (por ejemplo `SIGKILL` o corte de luz) y el perfil
quedó en HFP, la próxima ejecución de `start`, `stop`, `cancel` o del worker
detecta la sesión huérfana en `session.json` (pid muerto), restaura el audio y
limpia los archivos de estado. El lock de sesión
(`~/.local/state/qwerty-dictate/lock`) usa `flock(LOCK_EX|LOCK_NB)` sobre un
archivo persistente que no se deslinkea: el kernel libera el lock si el proceso
muere (el archivo queda en disco, pero sin lock activo) y así se evitan dos
sesiones simultáneas sin carreras de inodos. Si la restauración falla, el
worker conserva `session.json` para que el siguiente `start`/`stop` reintente.

Config de WirePlumber: `~/.config/wireplumber/wireplumber.conf.d/51-bluetooth-a2dp.conf`
tiene `bluetooth.autoswitch-to-headset-profile = false` a propósito, para que
PipeWire no baje solo a HSP/HFP cuando otra app abre el micrófono. **No hay que
tocarla**: qwerty-dictate hace el cambio y la restauración por su cuenta.

## Pegado del texto

Los parciales se escriben de forma atómica en
`~/.local/state/qwerty-dictate/partial.txt` (configurable con `partial_file`);
el texto final también queda en `~/.local/state/qwerty-dictate/last.txt`. El
log del worker está en `worker.log`.

Al finalizar una sesión (`stop`, timeout o `transcribe --paste`), si el texto no
está vacío:

- `type` (default): `wtype -- <texto>`.
- `ctrl-v`: `wl-copy` con el texto y después `wtype -M ctrl -k v -m ctrl`.
- `clipboard`: solo `wl-copy` (deja el texto en el portapapeles).
- `none`: no inserta nada; el texto igual queda en `partial.txt`/`last.txt` y
  en la salida de `stop`.

`cancel` no pega nada y borra `partial.txt` y `last.txt`.

### Tipeo en vivo (`live: true`)

Con `live: true` (y `paste: "type"`), durante la sesión el worker escribe en la
ventana enfocada el texto visible actual (commits + parcial abierto de TinyASR)
y lo mantiene sincronizado cuando el modelo corrige parciales o consolida
commits: calcula el prefijo común por caracteres (UTF-8), borra con
`wtype -k BackSpace` repetido solo la cola que sobró y escribe la cola nueva
con `wtype -- <texto>`. Las actualizaciones se throttlean a ~100 ms y solo se
lanza `wtype` si el texto cambió, sin bloquear la captura de audio.

Al terminar (`stop`/`max_seconds`), después de `finish()` sincroniza la ventana
al texto final exacto (corrige mayúsculas/puntuación o borra todo si quedó
vacío) y **no** vuelve a pegar con el modo de pegado normal, para no duplicar.
Al cancelar o ante un error se borran los caracteres tipeados en vivo antes de
salir (hasta donde `wtype` responda). Si `live` es `true` pero `paste` no es
`type`, `live` se ignora y se avisa en `worker.log`; el resto de los modos de
pegado y el flujo Bluetooth no cambian.

## Modelos

Directorio por defecto: `~/.local/share/qwerty-dictate/models/`.

| Archivo | Tamaño real | Requerido | Rol |
|---|---:|---|---|
| `en-es-it-pt.tzf` | 36,9 MB (36.923.569 bytes) | sí | Modelo ASR int4 (`es`, `en`, `it`, `pt`). |
| `silero_vad.onnx` | 2,2 MB (2.204.103 bytes) | sí | VAD usado por TinyASR y por `tinylid`. |
| `tinylid.bin` | 4,4 MB (4.443.098 bytes) | no | Detector de idioma para `lang: "auto"`. |
| `tinypar.tpar` | 0,8 MB (809.036 bytes) | no | Puntuación/mayúsculas (tinypar). |

Total ≈ 43,3 MB. Los modelos de TinyASR son Apache-2.0; el código de este repo
es MIT. `model download` baja los `.gz`, los descomprime con `gzip` y valida el
tamaño exacto cuando está pinneado; `model status` muestra `[ok]`, `[missing]`
o `[size]`.

## Desarrollo y pruebas

```sh
cargo test                              # 54 unit + 6 hex-ptt + 7 integración
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Los tests cubren: parser de CLI, config (defaults, overrides, errores),
lector WAV (PCM16/float32, mono/estéreo, rechazos), agregación de eventos
TinyASR (commits/partials/replace; los parciales se limpian en `Commit` y
`Replace`), parser de `pactl` (inglés y español),
planificador Bluetooth con un `pactl` fake (switch, restore idempotente,
rollback si falla el switch o no aparece la fuente, rollback también si falla
`short_sources`, modo `default` no toca BT, `bluetooth` sin card falla,
perfiles HFP con underscore y HSP), estado/lock/recuperación de sesión huérfana
(flock impide doble sesión y se libera al hacer drop o morir el proceso dueño,
`emergency_recover` rechaza sesión viva o lock tomado, conserva el estado si
falla el restore), verificación de modelos, pegado vacío, notificaciones
(mensajes de inicio/fin/cancelación/error, truncado a 80 caracteres, texto vacío
y envío inyectable con `notify` false), parseo de `input_event`/release PTT,
sincronización de tipeo en vivo (`live_edit` por chars con acentos/UTF-8,
refinamiento de parciales, commit/replace, cancelación con `Typist` fake) y dos
tests de integración de `ptt` (sesión ya activa sale 0 sin tocar nada; iniciar
`ptt` y cancelar desde otro proceso lo termina limpio).

El fixture `tests/fixtures/pactl_list_cards.txt` es una salida real del equipo
(4 cards, incluida la JBL TOUR ONE M2 con `a2dp-sink` AAC y
`headset-head-unit` CVSD) y se usa para probar el parser y el plan de
switch/restore.

Prueba real hecha en el equipo: transcripción de un WAV de 16 kHz con
`qwerty-dictate transcribe`, y sesión controlada con el JBL conectado
verificando que `pactl list cards` pasa de `a2dp-sink` (AAC) a
`headset-head-unit` (CVSD), que aparece y se usa `bluez_input.00:A4:1C:50:E9:99`,
y que al `stop`/`cancel` vuelve a `a2dp-sink` con default sink/source y
sink-inputs restaurados.

## Limitaciones conocidas

- En el firmware del JBL TOUR ONE M2 el único perfil HFP disponible es
  `headset-head-unit` (CVSD); el código prefiere mSBC si algún día aparece.
- `transcribe` solo acepta WAV a 16 kHz, mono o estéreo (el estéreo se
  downmixea), en PCM 16-bit o float32; otros sample rates o formatos se
  rechazan.
- `parec` necesita `--latency-msec=100 --raw` bajo PipeWire; el binario ya los
  pasa, pero tenelo en cuenta si replicás el comando a mano.
- `pw-record` es solo fallback si `parec` no puede lanzarse. Si `parec` arranca
  y muere (por ejemplo, fuente inválida al inicio), no se reintenta con
  `pw-record`: el worker ve el EOF del pipe, restaura el audio y termina solo.
- No hay UI ni streaming a stdout: los parciales van al archivo
  `partial.txt` y, con `live: true`, a la ventana enfocada; el texto final se
  pega o se imprime con `stop`/`transcribe`.
- `live` solo funciona con `paste: "type"` (`wtype`); con otros modos de pegado
  se ignora. El borrado en vivo usa `wtype -k BackSpace` por caracteres (no por
  grafemas combinados ni emoji ZWJ), así que texto con secuencias combinantes
  raras puede necesitar corrección manual.
- `ptt` lee `/dev/input/event*` sin `EVIOCGRAB` y requiere el usuario en el
  grupo `input`; si no se puede abrir ningún device, falla con error claro sin
  dejar sesión colgada.
- Un `SIGKILL` no puede ejecutar la restauración inline; queda cubierto por la
  recuperación de sesión huérfana en la próxima invocación.

## Troubleshooting

- **No aparece texto**: mirá `qwerty-dictate status --json`,
  `~/.local/state/qwerty-dictate/worker.log` y `partial.txt`. Verificá que
  `model status` dé todo `[ok]`, que `max_seconds` no se haya cortado antes, y
  probá `paste: "clipboard"` para aislar si el problema es `wtype` o el foco de
  la ventana. Asegurate de tener `wl-copy`/`wtype` en el `PATH`.
- **El perfil Bluetooth no vuelve**: corré `qwerty-dictate stop` o
  `qwerty-dictate cancel` (si el worker ya murió, la recuperación se dispara
  igual). Revisá `status` y `session.json`; como último recurso restaurá a mano:
  `pactl set-card-profile bluez_card.00_A4_1C_50_E9_99 a2dp-sink` y, si hace
  falta, `pactl set-default-sink`/`set-default-source`.
- **No aparece la fuente (`bluez_input.*`)**: el switch espera hasta 5 s; si no
  aparece hace rollback. Confirmá que el headset esté conectado y que la card
  ofrezca un perfil HFP con micrófono (`pactl list cards`). Reconectar el
  headset o reiniciar el stack Bluetooth suele destrabarlo.
- **“another dictation session is active”**: otra sesión tiene tomado el
  `flock` de `~/.local/state/qwerty-dictate/lock` (o hay un pid vivo según
  `session.json`); fijate con `qwerty-dictate status`. Si el proceso dueño
  murió, el kernel ya liberó el lock y la próxima ejecución arranca
  normalmente; el archivo `lock` puede quedar en disco, pero sin lock activo no
  bloquea.
- **`ptt` no reacciona al soltar `Super+Space`**: verificá que `id` incluya
  el grupo `input` y que haya `/dev/input/event*` legibles; mirá `worker.log` y
  `qwerty-dictate status`. Como alternativa usá `qwerty-dictate toggle`/`stop`/
  `cancel` a mano. Si el bind de qwertywm no dispara, confirmá que
  `Super+Space` esté mapeado a `qwerty-dictate ptt` y que el layout toggle
  esté en `Super+Alt+Space` (recargá con `qwertywmctl reload-config`).
- **Permisos/errores de archivo**: el usuario que corre el dictado necesita
  escribir `~/.config/qwerty-dictate`, `~/.local/state/qwerty-dictate` y el
  directorio de modelos; también leer `/proc/<pid>` para la detección de
  sesiones activas/huérfanas. Si la config tiene un error de parseo, el mensaje
  incluye el archivo y el campo.

## Desinstalación / rollback

```sh
qwerty-dictate cancel 2>/dev/null || true
rm -f ~/.local/bin/qwerty-dictate
rm -rf ~/.config/qwerty-dictate \
       ~/.local/share/qwerty-dictate \
       ~/.local/state/qwerty-dictate
```

Sacá también los binds de `~/.config/qwertywm/config` (o recargá con
`Super+Shift+c` después de borrarlos). Si sacaste el binario con una sesión a
medias o el audio quedó en HFP, restaurá el perfil con
`pactl set-card-profile bluez_card.00_A4_1C_50_E9_99 a2dp-sink` y verificá los
defaults con `pactl get-default-sink` / `pactl get-default-source`.

## Créditos

- [TinyASR](https://github.com/dkaraush/tinyasr) — modelo y runtime (Apache-2.0).
- [TelegramMessenger/TinyASR](https://huggingface.co/TelegramMessenger/TinyASR) — pesos descargables.
- Código de qwerty-dictate: licencia MIT (ver `LICENSE`).
