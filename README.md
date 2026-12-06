<div align="center">

<img src="assets/logo-island.png" alt="Wild Island" width="140" />

# Wild Island

**Una isla para el borde superior de tu pantalla en Windows 11.**
Hora, música, portapapeles, estantería de archivos, recordatorios, controles rápidos y más, en una cápsula negra que se despliega al pasar el ratón o con un clic.

![Windows 11](https://img.shields.io/badge/Windows-11-0078D4?logo=windows11&logoColor=white)
![Tauri 2](https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-backend-000000?logo=rust&logoColor=white)
![TypeScript](https://img.shields.io/badge/TypeScript-sin%20framework-3178C6?logo=typescript&logoColor=white)

</div>

Inspirada visualmente en Bloom e implementada desde cero. No sustituye ni modifica la barra de tareas, no necesita permisos de administrador y no hace consultas a servicios externos.

## Características

| | |
|---|---|
| 🏝️ **Cápsula compacta** | Hora (y fecha opcional) centrada en el borde superior. Ancho de 280 a 560 px y alto de 32 a 64 px. |
| 🖱️ **Hover o clic** | Elige por pantalla si la isla se abre al pasar el ratón o solo con un clic. También admite Tab y Escape. |
| 🫥 **Ocultar en el borde** | La cápsula se esconde y reaparece al acercar el ratón al borde. |
| 🖥️ **Varios monitores** | Una isla por pantalla, activable en una, varias o todas, cada una con su propia configuración. |
| ✨ **Desenfoque nativo** | Cristal real de Windows recortado a la silueta de la isla. Sin capturas de pantalla ni trucos de CSS. |
| 🎨 **Personalizable** | Temas, color de barra, acento, fuente (Nunito, Inter, JetBrains Mono y del sistema) y velocidad de las animaciones. |
| 🎵 **Música** | Carátula, progreso y controles de cualquier reproductor que publique su sesión en Windows. |
| 📋 **Portapapeles** | Historial de texto, enlaces, imágenes y archivos, con fijados y búsqueda. Respeta los formatos de exclusión de los gestores de contraseñas. |
| 📚 **Estantería** | Suelta archivos en la isla y vuelve a arrastrarlos a cualquier carpeta o aplicación. |
| ⏰ **Recordatorios** | Con repetición, aplazar y temporizador de enfoque. |
| 🧩 **Widgets** | Reloj, mundial, calendario, tareas, nota, cuenta atrás, batería, rendimiento, calculadora y cronómetro. |
| 🎚️ **Controles rápidos** | Volumen, brillo **por pantalla**, Wi-Fi, Bluetooth y modo de energía. |
| 🛠️ **Herramientas** | Captura, recorte, grabación con la Game Bar y selector de color. |
| 🔔 **Avisos** | Lista de notificaciones de Windows. |
| 🎮 **Pantalla completa** | Oculta la isla o muestra una tira con CPU, RAM, GPU y red, solo en la pantalla afectada. |

## Instalación

### Instalador

Descarga `Wild-Island_0.1.1_x64.msi` desde la página de [**Releases**](https://github.com/danimnr/WILD-ISLAND/releases) y ábrelo. Si ya tenías una versión anterior instalada, el instalador la actualiza. El instalador no configura el inicio automático con Windows.

> El instalador no está firmado digitalmente. Windows puede mostrar una advertencia de SmartScreen o de reputación, lo que no equivale por sí solo a un diagnóstico de seguridad. Mantén una sola instancia abierta.

### Desde el código

Requisitos: Windows 11, [Node.js LTS](https://nodejs.org/), [Rust](https://rustup.rs/) con destino MSVC, herramientas C++ y Windows SDK de Visual Studio, y WebView2 Runtime.

```powershell
npm.cmd ci
npm.cmd run tauri build -- --no-bundle
```

El ejecutable queda en `src-tauri\target\release\wild-island.exe`. También puedes abrir `iniciar.cmd`: lanza ese binario y, si no existe, instala las dependencias y lo compila.

Para generar el instalador (descarga WiX la primera vez, por lo que necesita Internet):

```powershell
npm.cmd run tauri build
```

El `.msi` queda en `src-tauri\target\release\bundle\msi\`. Cierra Wild Island antes de compilar: si está abierto, Windows bloquea el ejecutable.

Para desarrollar:

```powershell
npm.cmd run tauri dev
```

`npm.cmd run build` solo comprueba TypeScript y genera la interfaz. `npm.cmd run dev` muestra una vista previa en el navegador sin conexión nativa: no hay música, batería, monitores ni desenfoque, y no inventa datos.

## Uso

- **Abrir:** pasa el ratón sobre la cápsula, o púlsala si la isla está en modo clic. En modo clic, pliégala con el botón de flecha de la cabecera o con Escape.
- **Ajustes:** menú de tres puntos → **Ajustes** → Aspecto, Tamaño, Comportamiento, Funciones y Monitores.
- **Monitores:** en **Ajustes → Monitores** activas la isla en las pantallas que quieras. Cada isla guarda su configuración y la de una pantalla desconectada se conserva para cuando vuelva. Siempre debe quedar una isla activa.
- **Estantería:** arrastra archivos a la isla (se abre sola en la pestaña) y vuélvelos a arrastrar donde quieras.
- **Micrófono:** `Ctrl+Alt+M` silencia todos los micrófonos.

## Diseño técnico

- **Tauri 2 + Rust + TypeScript/CSS**, sin framework de interfaz.
- Música mediante GSMTC y eventos de Windows, sin sondeo.
- Reloj alineado al siguiente minuto; batería cada 30 s; detección de pantalla completa cada 750 ms. Sin bucle de renderizado continuo.
- **Una ventana nativa por pantalla** de 600×320 lógicos con superficie transparente. Una región Win32 recorta la interacción y el hover o clic anima solo la superficie CSS, sin saltos del viewport.
- **Desenfoque** con `Windows.UI.Composition.CreateHostBackdropBrush` por debajo de WebView2. Requiere los efectos de transparencia de Windows.
- **Identidad de monitor** por la ruta de dispositivo de Windows, no por el orden de enumeración. Perfiles en `monitors.json` y preferencias de interfaz en `monitor-prefs.json`.
- **Brillo** por DDC/CI o WMI con destino explícito por pantalla; si una pantalla no es compatible, se indica el motivo en lugar de simularlo.
- Sin fuentes remotas, administrador, hooks globales, ejecución de comandos desde la interfaz ni modificación del shell. CSP restringida a recursos locales e IPC.
- Las animaciones respetan la preferencia de movimiento reducido del sistema.

## Estado y límites

Probado en Windows 11 con dos monitores 2560×1440 al 100 % de escala. Sin verificar: conexión de monitores en caliente, otras escalas de pantalla, monitores sin DDC/CI y el arrastre de archivos entre islas. La captura de pantalla sigue limitada al monitor principal.

## Documentación

- [CONTINUIDAD.md](CONTINUIDAD.md): decisiones, contratos, incidencias y resultados de verificación. Léelo antes de modificar el proyecto.
- [PLAN-MULTIMONITOR.md](PLAN-MULTIMONITOR.md): diseño y contratos del soporte multimonitor.
- `package-lock.json` y `src-tauri/Cargo.lock` fijan las dependencias resueltas; deben conservarse.

## Licencia

Copyright © 2026 danimnr. Wild Island es software libre bajo la licencia [GNU GPL v3](LICENSE). Puedes usarlo, estudiarlo y modificarlo, pero si distribuyes el programa o una versión modificada debes hacerlo bajo la misma licencia, con el código fuente disponible y manteniendo el aviso de autoría. No se permite convertirlo en software cerrado.
