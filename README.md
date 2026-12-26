<div align="center">
  <img src="icon.png" alt="Icono de Show the Lyrics Horizon" width="180" />

  # Show the Lyrics Horizon

  **Letras sincronizadas, música propia y estilo dentro de Minecraft.**

  [![Versión](https://img.shields.io/badge/Horizon-1.26.2-7c3aed?style=for-the-badge)](horizon-mod.toml)
  [![Último commit](https://img.shields.io/github/last-commit/redere1234/show-the-lyrics-horizon?style=for-the-badge)](https://github.com/redere1234/show-the-lyrics-horizon/commits/main)
  [![Licencia MIT](https://img.shields.io/badge/licencia-MIT-22c55e?style=for-the-badge)](LICENSE)

  <a href="https://github.com/redere1234/show-the-lyrics-horizon/releases/latest">Descargar mod 1.26.2</a>
  ·
  <a href="#música-de-servidor">Servidores</a>
  ·
  <a href="#youtube-opcional">YouTube</a>
  ·
  <a href="#complemento-necesario-mi-música">Instalar Mi Música</a>
  ·
  <a href="#controles">Controles</a>
</div>

## ¿Qué hace?

**Show the Lyrics Horizon** convierte tus sesiones de Minecraft en una experiencia musical: reproduce tus canciones desde el paquete de recursos **Mi Música** y muestra sus letras sincronizadas con el ritmo, tanto en pantalla como en el mundo.

En un servidor con el mod, todos oyen la misma música a la vez (cola visible, pausa para todos, votar para saltar) y, si quieres, puedes sincronizar letras con videos de YouTube usando el companion opcional.

## Complemento necesario: Mi Música

> **Importante:** si quieres escuchar música dentro del mod, necesitas instalar también [`MiMusica-1.16.0.zip`](MiMusica-1.16.0.zip). El `.hmod` instala el mod, pero el complemento **Mi Música** contiene las canciones, carpetas de recursos, herramientas y letras que el mod utiliza. Sin él, el mod puede abrirse, pero no tendrá canciones propias para reproducir.

### Cómo instalar Mi Música

1. Descarga el mod [`musica-cliente-1.26.2.hmod`](https://github.com/redere1234/show-the-lyrics-horizon/releases/latest) y el complemento [`MiMusica-1.16.0.zip`](MiMusica-1.16.0.zip).
2. Extrae `MiMusica-1.16.0.zip`. Dentro encontrarás una carpeta llamada `MiMusica`.
3. Copia esa carpeta completa dentro de la carpeta `resourcepacks` de Minecraft. También puedes abrirla desde **Opciones → Paquetes de recursos → Abrir carpeta**.
4. Mete tus canciones en `MiMusica/PON_TUS_CANCIONES_AQUI/`. Se admiten formatos como `mp3`, `m4a`, `wav`, `flac`, `ogg`, `opus`, `webm` y `mp4`.
5. Ejecuta `AGREGAR_CANCIONES.bat` para convertir y preparar las canciones. Esta herramienta también intenta encontrar letras sincronizadas y calcula el ritmo.
6. Si quieres revisar o corregir resultados, ejecuta `PREPARAR_CANCIONES.bat`.
7. Abre Minecraft, activa **Mi Musica** en **Opciones → Paquetes de recursos** y deja el mod activado en **Opciones → Mods**.
8. Si el paquete ya estaba activo, pulsa `F3 + T` para recargar los recursos.

Para obtener mejores resultados, usa nombres como `Artista - Título`. Si tienes un archivo de letra sincronizada `.lrc`, colócalo junto a la canción con el mismo nombre.

## Instalación del mod

Desde la 1.25.0 hay **dos** `.hmod` en [Releases](https://github.com/redere1234/show-the-lyrics-horizon/releases/latest):

- `musica-cliente-1.26.2.hmod`: para tu Minecraft y el de cada jugador. Es solo de cliente, así que entras a **cualquier** servidor, tenga o no el mod.
- `musica-servidor-1.26.2.hmod`: solo para la carpeta `horizon-mods` del servidor dedicado. Los jugadores no lo necesitan para entrar.

Quita el `musica.hmod` viejo antes de poner el nuevo (solo puede haber uno con el id `musica`).

1. Pon `musica-cliente-1.26.2.hmod` en `%APPDATA%\horizon\horizon-mods`.
2. Abre Horizon y entra en **Opciones → Mods**.
3. Activa **Show the Lyrics Horizon** y reinicia el juego si Horizon lo solicita.
4. Instala y activa también el paquete de recursos **Mi Musica** siguiendo los pasos anteriores.

## Música de servidor

- Pon canciones `.ogg` o `.mp3` (con su `.lrc` si quieres) en `horizon-mod-data/musica/servidor/` del servidor.
- Al entrar, el menú `J` muestra la pestaña del servidor: biblioteca, cola con la cara de quien puso cada canción, pausa para todos, ±10 s, votar para saltar y rocola en el mundo.
- **Escuchar por mi cuenta** te saca del sincronizado: la biblioteca del servidor pasa a ser solo tuya. **Volver con todos** te devuelve a la música compartida.
- En tu mundo de un jugador el mod funciona en modo normal; si lo abres a LAN, tu mundo hace de servidor de música.

## YouTube (opcional)

Sincroniza letras con un video de YouTube o YouTube Music. El audio sale del reproductor oficial de YouTube en tu navegador; el mod muestra la letra a tiempo.

1. Instala [Node.js](https://nodejs.org/) 20 o más nuevo (o `winget install OpenJS.NodeJS.LTS`).
2. Descarga `musica-companion-1.26.2.zip` de Releases, extráelo y abre `Start-Companion.cmd`. Deja esa ventana abierta.
3. Se abre una página en tu navegador: pega el enlace del video y pulsa **Enviar a Minecraft**.
4. En Minecraft: `J`, clic en el buscador, `Ctrl+V` y `Enter` (también puedes escribir el enlace a mano). Pulsa Play en la página.
5. La letra se busca sola en LRCLIB con el título del video; si no acierta, corrige artista y canción y elige otra.

Deja la página visible (YouTube no deja reproducir oculto). `M` lo detiene, `,` y `.` ajustan el retraso y se guarda por video. No funciona en servidores con música compartida. El companion solo escucha en tu PC (127.0.0.1), no pide claves y no guarda audio ni video.

## Controles

| Tecla | Acción |
|:---:|---|
| `J` | Abrir el menú de música |
| `M` | Reproducir o detener |
| `N` | Siguiente canción |
| `B` | Canción anterior |
| `K` | Mostrar u ocultar las letras |
| `,` / `.` | Ajustar el retraso de la letra |
| `Y` | Cambiar la lista que suena |
| `O` | Tomar una foto |

Todas las teclas se cambian en el menú (`J`), pestaña **Teclas** ⌨ (haz clic en una y pulsa la nueva; `Esc` cancela), o en **Opciones → Controles → Show the Lyrics Horizon**. El menú y los avisos salen en el idioma del juego (inglés por defecto; español de España y de México).

## Estructura del complemento Mi Música

```text
MiMusica/
├── PON_TUS_CANCIONES_AQUI/       # Coloca aquí tus canciones y archivos .lrc
├── assets/musica/canciones/      # Canciones preparadas para el juego
├── assets/musica/letras/         # Letras sincronizadas (.lrc)
├── assets/musica/ritmo/          # Ritmo de cada canción (lo crea AGREGAR)
├── assets/musica/info/           # De dónde salió cada letra y su confianza (lo crea AGREGAR)
├── assets/musica/sounds/         # Sonidos convertidos
├── AGREGAR_CANCIONES.bat         # Agrega y prepara canciones nuevas
├── PREPARAR_CANCIONES.bat        # Revisa letras, datos y sincronización
└── pack.mcmeta                   # Metadatos del paquete de recursos
```

## Contenido del repositorio

- `icon.png`: icono actual del mod, 512×512.
- `horizon-mod.toml`: metadatos y versión de Horizon.
- `src/lib.rs`, `src/lang.rs`, `src/playlists.rs`: código del cliente; `src/servidor.rs`: música de servidor; `src/online.rs`: puente con YouTube.
- `companion/`: companion de YouTube (Node.js) y sus pruebas.
- `compilar-cliente.bat` y `compilar-servidor.bat`: compilan cada `.hmod` en Windows (ver `COMO-COMPILAR.txt`).
- `docs/cambios/`: notas de cada versión desde la 1.19.4.
- `assets/musica/`: fuentes (con sus licencias), idiomas y recursos del mod.
- `MiMusica-1.16.0.zip`: complemento de recursos necesario para usar música. La versión anterior del complemento (1.15.0) ya no está en el repositorio; tus canciones ya preparadas siguen valiendo con cualquiera de los dos.
- `.github/`: compilación automática (GitHub Actions). Cada etiqueta `vX.Y.Z` publica su `.hmod` en [Releases](https://github.com/redere1234/show-the-lyrics-horizon/releases/latest).
- `musica-cliente-1.26.2.hmod`, `musica-servidor-1.26.2.hmod` y `musica-companion-1.26.2.zip` (en [Releases](https://github.com/redere1234/show-the-lyrics-horizon/releases/latest)).

## Novedades de la versión 1.26.2

- **Servidor:** un jugador sin el mod (Java normal, o alguien que se fue) ya no frena la música. La espera antes de cada canción y los votos para saltar solo cuentan a los jugadores conectados que tienen el mod y escuchan juntos.

## Novedades de la versión 1.26.1

- **Videos que no se dejan insertar (error 150/101):** muchos videos oficiales de disqueras prohíben reproducirse fuera de YouTube. Ahora el companion busca otras subidas de la misma canción y prueba hasta encontrar una que sí suene.
- El companion se abre en `localhost` en vez de `127.0.0.1`, que YouTube reconoce mejor como sitio que inserta el video.
- Mensaje claro para el error 153 (página abierta como archivo).

## Novedades de la versión 1.26.0

- **YouTube y YouTube Music** con el companion opcional (idea y primera versión de un fan, integrada y mejorada): enlace + `Enter` en el buscador del menú `J`, letra de LRCLIB buscada y elegida sola según el título y la duración del video, retraso guardado por video.
- La letra de YouTube avanza suave entre reportes (antes saltaba cada 200 ms).
- Al pasar de YouTube a tus canciones, el cambio tarda ~1 s en vez de 4 s y nunca suenan juntas.
- YouTube se apaga solo si el mundo resulta ser un servidor con música compartida, para no pelear con ella.
- Companion en español, sin dependencias raras: solo pide Node.js.
- Acepta enlaces `m.youtube.com`.
- README y paquetes al día: el README de la fuente seguía diciendo 1.20.0 / SDK 7ec3f5b.
- GitHub Actions compila los dos `.hmod` (cliente y servidor), corre las pruebas de Rust y del companion y publica todo en Releases.

## Novedades de las versiones 1.17.0 a 1.25.0

- **1.25.0:** dos `.hmod` (cliente y servidor dedicado): entras a cualquier servidor sin que te saque.
- **1.24.0:** escuchar por tu cuenta en un servidor; tu mundo local vuelve al modo original.
- **1.23.x:** rocola en el mundo, caras de los jugadores, mini reproductor movible, cola más compacta.
- **1.22.0:** música del servidor por un flujo de audio continuo (Horizon c666da0), sincronización más exacta.
- **1.21.0:** canciones de una hora o más, quitar tus canciones de la cola.
- **1.20.0:** todos empiezan a la vez, MP3, mover la canción para todos.
- **1.17.0–1.19.x:** música compartida en servidores y sus arreglos de sincronización.

Las notas completas están en `docs/cambios/`.

## Novedades de la versión 1.16.1

- Actualizado a Horizon Nightly 2026-12-20 (build `c666da0`). Sin cambios de funciones; `MiMusica-1.16.0.zip` sigue sirviendo.

## Novedades de la versión 1.16.0

- **Idioma del juego:** el menú, el recuadro «Sonando ahora», los avisos y los nombres de las teclas salen en el idioma de Minecraft: inglés por defecto, y en español (España y México) con el mismo texto de siempre. Si cambias el idioma con el juego abierto, el mod cambia con él.
- **Pestaña Teclas** ⌨ en el menú (`J`): haz clic en una tecla, pulsa la nueva y listo (`Esc` cancela; `Mayús`, `Ctrl` y `Alt` se pueden combinar). Si otra acción ya usa esa tecla, el aviso te lo dice. **Restablecer teclas** las devuelve a las de fábrica.
- **Chispas** (pestaña Ritmo y **Opciones → Mods**): chispas de colores que saltan de la letra en cada golpe, en pantalla, en el mundo y en la vista previa. Necesitan una canción con ritmo calculado. Vienen apagadas.
- **Tema del menú** (pestaña Estilo y **Opciones → Mods**): Morado (el de siempre), Océano, Atardecer, Bosque, Carbón, Caramelo y Dorado.
- **El ajuste de la letra con `,` y `.` se guarda** entre partidas, por canción (en `horizon-mod-data/musica/desfases.txt`). El aviso dice el número exacto para poner en **PREPARAR_CANCIONES.bat**; cuando lo guardas allí, el ajuste guardado del juego se borra solo para que no se sume dos veces.
- **Mi Música 1.16.0**: solo cambia `LEEME.txt` (pestaña Teclas, ajuste guardado) y la descripción del paquete. Las herramientas y tus canciones no cambian; el complemento 1.15.0 sigue sirviendo.

## Novedades de la versión 1.15.0

- Actualizado a Horizon Nightly 2026-12-13 (build `7ec3f5b`).
- **Repetir una** vuelve a poner la misma canción aunque la hayas elegido fuera de la lista que suena (antes podía saltar a otra), y **Anterior** después de 3 segundos reinicia esa misma canción.
- Con **Repetir: no**, al acabar la lista aparece «Fin de la lista» y `M` la empieza de nuevo desde la primera.
- Las fuentes de la opción **Fuente** se ven con su nombre en **Opciones → Mods** (antes salía la clave sin traducir).
- Las listas muy largas (cientos de canciones) ya no frenan el menú.
- El recuadro «Sonando ahora» corta con «…» los nombres largos en vez de salirse, y los avisos largos se encogen para caber en pantallas estrechas.
- El menú (`J`) muestra las teclas que tengas puestas en **Controles** (y la de la foto), desenfoca el mundo de detrás según tu opción de desenfoque, y la búsqueda `?` vuelve a mostrar las canciones por revisar.
- Limpieza: fuera el `mod.wasm` viejo, los `.hmod` de `releases/` (siguen en [Releases](https://github.com/redere1234/show-the-lyrics-horizon/releases/latest)), `uses.json`, código sin uso (chispas, destello, diagnóstico, temas del menú) y sus textos de idioma.
- **Mi Música 1.15.0**: `pack.mcmeta` con descripción nueva (formato 97, Minecraft 26.3) y `LEEME.txt` al día (teclas `Y` y `O`, pestañas del menú, búsqueda, carpetas). Las herramientas y tus canciones no cambian.

## Novedades de la versión 1.14.3

- Listas propias: en el menú (`J`), pestaña **Listas**, crea tus listas, añade canciones con `+` y ordénalas; `Y` cambia la lista que suena.
- `O` saca una foto.
- Compilado para Horizon `f1bb66f` (Nightly 2026-11-22). La versión de `Cargo.toml` coincide con la del mod.

## Novedades de la versión 1.14.4

- Actualizado a la última versión de Horizon (Nightly 2026-12-06, build `11cd443`). Sin cambios de funciones respecto a 1.14.3.

## Novedades de la versión 1.14.1

- Menú de música con búsqueda por artista, título, número de canción y estado de la letra.
- Reproducción aleatoria, repetición de lista, repetición de una canción y reproducción sin repetición.
- Transición suave entre canciones, ajuste de sincronización global y ajuste independiente por canción.
- Más de treinta estilos visuales, colores, fuentes, posiciones, efectos de ritmo y visualizador.
- Atajos configurables desde los controles de Horizon: reproducir, siguiente, anterior, menú, letras,
  captura y ajuste rápido del retraso.
- Carga tolerante de canciones y recursos: las canciones disponibles se detectan después de `F3 + T`,
  se ignoran archivos inválidos y se conserva la reproducción aunque falten letras o datos de ritmo.

> **Playlist personalizada:** en 1.14.1 la lista de reproducción se construye desde las canciones
> detectadas y puede ordenarse con búsqueda, aleatorio y repetición. La edición y guardado de varias
> playlists con nombre queda reservada para una versión posterior; no es necesario modificar el `.hmod`
> para preparar canciones nuevas.

## Compilación desde el código fuente

Este repositorio contiene exactamente el código del `.hmod` publicado (cada versión tiene su etiqueta `vX.Y.Z`; GitHub Actions lo compila en cada cambio y lo publica al crear la etiqueta). Para recompilar: instala Rust y `cargo install --locked --git https://github.com/horizon-rust/horizon cargo-horizon-mod`, y en esta carpeta ejecuta `cargo horizon-mod build --wasm` (descarga el SDK fijado en `Cargo.toml`, `[package.metadata.horizon] sdk`, y el toolchain de Rust indicado). El paquete queda en `target/horizon-mod/musica.hmod`; compruébalo con `cargo horizon-mod check target/horizon-mod/musica.hmod`.

## English

### What is it?

**Show the Lyrics Horizon** plays your own music in Minecraft and displays synchronized lyrics in the world or on screen. The mod is designed to work together with the **Mi Música** resource pack.

> **Important:** if you want to listen to music, you must install [`MiMusica-1.16.0.zip`](MiMusica-1.16.0.zip) as well as the `.hmod` file. The mod alone does not include your personal songs.

### Installation

1. Download [`musica-1.16.1.hmod`](https://github.com/redere1234/show-the-lyrics-horizon/releases/latest) and [`MiMusica-1.16.0.zip`](MiMusica-1.16.0.zip).
2. Install the `.hmod` in Horizon through **Options → Mods**, then enable **Show the Lyrics Horizon**.
3. Extract `MiMusica-1.16.0.zip`. Copy the complete `MiMusica` folder into Minecraft's `resourcepacks` folder. You can open that folder from **Options → Resource Packs → Open Pack Folder**.
4. Put your songs in `MiMusica/PON_TUS_CANCIONES_AQUI/`. Supported formats include `mp3`, `m4a`, `wav`, `flac`, `ogg`, `opus`, `webm` and `mp4`.
5. Run `AGREGAR_CANCIONES.bat` to prepare new songs and search for synchronized lyrics. Run `PREPARAR_CANCIONES.bat` if you need to review or correct a song.
6. Activate **Mi Musica** in **Options → Resource Packs**. If it was already enabled, press `F3 + T` to reload the resources.

For better results, name files like `Artist - Title`. If you already have a synchronized `.lrc` file, place it beside the song using the same filename.

### Main controls

| Key | Action |
|:---:|---|
| `J` | Open the music menu |
| `M` | Play or stop the current song |
| `N` | Next song |
| `B` | Previous song |
| `K` | Show or hide lyrics |
| `,` / `.` | Adjust lyric timing |
| `Y` | Switch playlist |
| `O` | Take a photo |

Every key can be changed in the menu (`J`), **Keys** tab ⌨ (click one and press the new key; `Esc` cancels), or in **Options → Controls → Show the Lyrics Horizon**. The menu and messages follow the game's language (English by default; Spanish for Spain and Mexico).


### YouTube (optional)
Synchronize lyrics with a YouTube or YouTube Music video. The audio plays through the official YouTube player in your browser, while the mod displays the lyrics in real time.

1. Install Node.js 20 or newer (or use `winget install OpenJS.NodeJS.LTS`).

2. Download `musica-companion-1.26.2.zip` from the Releases section, extract it, and run `Start-Companion.cmd`. Keep this window open.

3. A page will open in your browser; paste the video link and click "Send to Minecraft."

4. In Minecraft: press 'J', click the search bar, press Ctrl+V, and hit Enter (you can also type the link manually). Click "Play" on the webpage.

5. The lyrics are automatically fetched from LRCLIB based on the video title. If the result is incorrect, update the artist and song name, then select the correct entry.

Keep the webpage visible (YouTube does not allow playback if the tab is hidden). Press 'M' to stop playback; use the ',' and '.' keys to adjust the delay (settings are saved per video). This feature does not work on servers with shared music. The companion tool only listens locally on your PC (127.0.0.1); it does not request any credentials, nor does it store audio or video content.



### What's new in 1.16.1

- Built for Horizon Nightly 2026-12-20 (`c666da0`). No feature changes; `MiMusica-1.16.0.zip` still works.

### What's new in 1.16.0

- **Game language:** the menu, the now-playing box, messages and key names follow Minecraft's language: English by default, Spanish (Spain and Mexico) with the same text as before. Change the language in game and the mod follows.
- **Keys tab** ⌨ in the menu (`J`): click a key, press the new one (`Esc` cancels; Shift, Ctrl and Alt combine). You're told when another action already uses that key. **Reset keys** restores the defaults.
- **Sparks** (Rhythm tab and **Options → Mods**): coloured sparks jump off the lyrics on each beat, on screen, in the world and in the preview (songs with a rhythm file). Off by default.
- **Menu theme** (Style tab and **Options → Mods**): Purple (as before), Ocean, Sunset, Forest, Carbon, Candy and Gold.
- **The `,` / `.` lyric timing is saved** between sessions, per song (`horizon-mod-data/musica/desfases.txt`). The message gives the exact number for **PREPARAR_CANCIONES.bat**; once you save it there, the kept in-game adjustment drops itself so it never counts twice.
- **Mi Música 1.16.0**: only `LEEME.txt` (Keys tab, saved timing) and the pack description change; tools and songs are unchanged.

### What's new in 1.15.0

- Built for Horizon Nightly 2026-12-13 (`7ec3f5b`).
- *Repeat one* replays the same song even when it was picked from outside the playlist in use; *Previous* after 3 seconds restarts that song; with *Repeat: off* the end of the list says so and `M` starts it again.
- Real-font names show translated in **Options → Mods**; long playlists no longer slow the menu; long song names and messages fit the screen.
- The menu shows your actual key bindings, blurs the world behind it, and the `?` search lists songs to review again.
- Removed the stale `mod.wasm`, old `.hmod` files (still on [Releases](https://github.com/redere1234/show-the-lyrics-horizon/releases/latest)), `uses.json` and unused code. **Mi Música 1.15.0** has a new pack description (format 97, Minecraft 26.3) and an updated `LEEME.txt`; tools and songs are unchanged.

## Créditos y licencia

Creado por **Dinorap4009** y publicado bajo licencia **MIT**. No es un producto oficial de Mojang ni de Microsoft.

<div align="center">
  <sub>Haz que cada canción tenga su propio momento.</sub>
</div>
