<div align="center">
  <img src="icon.png" alt="Icono de Show the Lyrics Horizon" width="180" />

  # Show the Lyrics Horizon

  **Letras sincronizadas, música propia y estilo dentro de Minecraft.**

  [![Versión](https://img.shields.io/badge/Horizon-1.14.4-7c3aed?style=for-the-badge)](horizon-mod.toml)
  [![Último commit](https://img.shields.io/github/last-commit/redere1234/show-the-lyrics-horizon?style=for-the-badge)](https://github.com/redere1234/show-the-lyrics-horizon/commits/main)
  [![Licencia MIT](https://img.shields.io/badge/licencia-MIT-22c55e?style=for-the-badge)](LICENSE)

  <a href="https://github.com/redere1234/show-the-lyrics-horizon/releases/download/v1.14.3/musica-1.14.3.hmod">Descargar mod 1.14.4</a>
  ·
  <a href="#complemento-necesario-mi-música">Instalar Mi Música</a>
  ·
  <a href="#controles">Controles</a>
</div>

## ¿Qué hace?

**Show the Lyrics Horizon** convierte tus sesiones de Minecraft en una experiencia musical: reproduce tus canciones desde el paquete de recursos **Mi Música** y muestra sus letras sincronizadas con el ritmo, tanto en pantalla como en el mundo.

## Complemento necesario: Mi Música

> **Importante:** si quieres escuchar música dentro del mod, necesitas instalar también [`MiMusica-1.13.0.zip`](MiMusica-1.13.0.zip). El `.hmod` instala el mod, pero el complemento **Mi Música** contiene las canciones, carpetas de recursos, herramientas y letras que el mod utiliza. Sin él, el mod puede abrirse, pero no tendrá canciones propias para reproducir.

### Cómo instalar Mi Música

1. Descarga el mod [`musica-1.14.3.hmod`](https://github.com/redere1234/show-the-lyrics-horizon/releases/download/v1.14.3/musica-1.14.3.hmod) y el complemento [`MiMusica-1.13.0.zip`](MiMusica-1.13.0.zip).
2. Extrae `MiMusica-1.13.0.zip`. Dentro encontrarás una carpeta llamada `MiMusica`.
3. Copia esa carpeta completa dentro de la carpeta `resourcepacks` de Minecraft. También puedes abrirla desde **Opciones → Paquetes de recursos → Abrir carpeta**.
4. Mete tus canciones en `MiMusica/PON_TUS_CANCIONES_AQUI/`. Se admiten formatos como `mp3`, `m4a`, `wav`, `flac`, `ogg`, `opus`, `webm` y `mp4`.
5. Ejecuta `AGREGAR_CANCIONES.bat` para convertir y preparar las canciones. Esta herramienta también intenta encontrar letras sincronizadas y calcula el ritmo.
6. Si quieres revisar o corregir resultados, ejecuta `PREPARAR_CANCIONES.bat`.
7. Abre Minecraft, activa **Mi Musica** en **Opciones → Paquetes de recursos** y deja el mod activado en **Opciones → Mods**.
8. Si el paquete ya estaba activo, pulsa `F3 + T` para recargar los recursos.

Para obtener mejores resultados, usa nombres como `Artista - Título`. Si tienes un archivo de letra sincronizada `.lrc`, colócalo junto a la canción con el mismo nombre.

## Instalación del mod

1. Descarga e instala el archivo `.hmod` desde [`musica-1.14.3.hmod`](https://github.com/redere1234/show-the-lyrics-horizon/releases/download/v1.14.3/musica-1.14.3.hmod).
2. Abre Horizon y entra en **Opciones → Mods**.
3. Activa **Show the Lyrics Horizon** y reinicia el juego si Horizon lo solicita.
4. Instala y activa también el paquete de recursos **Mi Musica** siguiendo los pasos anteriores.

## Controles

| Tecla | Acción |
|:---:|---|
| `J` | Abrir el menú de música |
| `M` | Reproducir o detener |
| `N` | Siguiente canción |
| `B` | Canción anterior |
| `K` | Mostrar u ocultar las letras |
| `,` / `.` | Ajustar el retraso de la letra |
| `O` | Tomar una foto |

## Estructura del complemento Mi Música

```text
MiMusica/
├── PON_TUS_CANCIONES_AQUI/       # Coloca aquí tus canciones y archivos .lrc
├── assets/musica/canciones/      # Canciones preparadas para el juego
├── assets/musica/letras/         # Letras sincronizadas
├── assets/musica/sounds/         # Sonidos convertidos
├── AGREGAR_CANCIONES.bat         # Agrega y prepara canciones nuevas
├── PREPARAR_CANCIONES.bat        # Revisa letras, datos y sincronización
└── pack.mcmeta                   # Metadatos del paquete de recursos
```

## Contenido del repositorio

- `icon.png`: icono actual del mod, 512×512.
- `horizon-mod.toml`: metadatos y versión de Horizon.
- `src/lib.rs`: código fuente.
- `mod.wasm`: binario compilado.
- `assets/musica/`: fuentes, idiomas y recursos del mod.
- `MiMusica-1.13.0.zip`: complemento de recursos necesario para usar música.
- `musica-1.14.3.hmod` (en [Releases](https://github.com/redere1234/show-the-lyrics-horizon/releases/tag/v1.14.3)): paquete `.hmod` listo para cargar.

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

Este repositorio contiene exactamente el código del `.hmod` publicado (cada versión tiene su etiqueta `vX.Y.Z`). Para recompilar: instala Rust y `cargo install --locked --git https://github.com/horizon-rust/horizon cargo-horizon-mod`, y en esta carpeta ejecuta `cargo horizon-mod build --wasm` (descarga el SDK fijado en `Cargo.toml`, `[package.metadata.horizon] sdk`, y el toolchain de Rust indicado). El paquete queda en `target/horizon-mod/musica.hmod`; compruébalo con `cargo horizon-mod check target/horizon-mod/musica.hmod`.

## English

### What is it?

**Show the Lyrics Horizon** plays your own music in Minecraft and displays synchronized lyrics in the world or on screen. The mod is designed to work together with the **Mi Música** resource pack.

> **Important:** if you want to listen to music, you must install [`MiMusica-1.13.0.zip`](MiMusica-1.13.0.zip) as well as the `.hmod` file. The mod alone does not include your personal songs.

### Installation

1. Download [`musica-1.14.3.hmod`](https://github.com/redere1234/show-the-lyrics-horizon/releases/download/v1.14.3/musica-1.14.3.hmod) and [`MiMusica-1.13.0.zip`](MiMusica-1.13.0.zip).
2. Install the `.hmod` in Horizon through **Options → Mods**, then enable **Show the Lyrics Horizon**.
3. Extract `MiMusica-1.13.0.zip`. Copy the complete `MiMusica` folder into Minecraft's `resourcepacks` folder. You can open that folder from **Options → Resource Packs → Open Pack Folder**.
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
| `O` | Take a photo |

## Créditos y licencia

Creado por **Dinorap4009** y publicado bajo licencia **MIT**. No es un producto oficial de Mojang ni de Microsoft.

<div align="center">
  <sub>Haz que cada canción tenga su propio momento.</sub>
</div>
