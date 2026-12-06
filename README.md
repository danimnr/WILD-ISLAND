# Wild Island

Island personal para Windows 11, inspirada visualmente en Bloom e implementada desde cero. No sustituye ni modifica la barra de tareas.

## Uso

- La cápsula aparece centrada en el borde superior del monitor principal.
- Pasa el ratón para desplegarla; retíralo para contraerla. También admite Tab y Escape.
- Para cambiar las proporciones compactas: menú de tres puntos → **Tamaño de la isla**. Ajusta **Ancho** (280–560 px) y **Alto** (32–64 px); se guardan al soltar el control. **Restablecer** recupera 380×42. La vista en miniatura mantiene la proporción real.
- La vista compacta muestra la hora (opcionalmente la fecha). Al desplegar aparece una barra de pestañas: Inicio, Música, Portapapeles, Estantería, Recordatorios, Widgets, Controles, Herramientas y Avisos.
- Arrastra archivos a la isla (se abre sola en la Estantería) y vuélvelos a arrastrar a cualquier carpeta o aplicación.
- Ajustes (menú de tres puntos): Aspecto (tema, color, acento, desenfoque, fuente, velocidad de animaciones), Tamaño, Comportamiento (ocultar hasta pasar el ratón, pantalla completa: ocultar o tira de estado, retardos, formato de hora) y Funciones (secciones visibles y opciones de cada una).
- Ctrl+Alt+M silencia todos los micrófonos.

Abre `iniciar.cmd` para lanzar el binario release. Si aún no existe, el lanzador instala las dependencias y lo compila; esa primera vez requiere las herramientas de desarrollo indicadas abajo.

## Ejecutar

Binario local tras compilar:

```text
src-tauri\target\release\wild-island.exe
```

No necesita servidor de desarrollo para ejecutar ese binario. Mantén una sola instancia abierta. No se ha añadido instalador, firma digital ni inicio automático. La compilación local no está firmada; Windows puede advertir sobre reputación, lo que no equivale por sí solo a un diagnóstico de seguridad.

## Desarrollo

Requisitos: Windows 11, Node.js LTS, Rust con destino MSVC, herramientas C++ y Windows SDK de Visual Studio, y WebView2 Runtime.

```powershell
npm.cmd ci
npm.cmd run tauri dev
```

`iniciar.cmd` ejecuta la compilación release, no el servidor de desarrollo. La primera compilación descarga dependencias y necesita Internet; la aplicación no incorpora consultas a servicios externos.

Compilación de producción sin instalador:

```powershell
npm.cmd run tauri build -- --no-bundle
```

`npm.cmd run build` solo comprueba TypeScript y genera la interfaz. No verifica el backend ni crea la aplicación Windows. `npm.cmd run dev` muestra una vista previa sin conexión nativa; no inventa música ni batería.

## Diseño técnico

- Tauri 2 + Rust + TypeScript/CSS sin framework.
- Música mediante GSMTC y eventos de Windows, sin sondeo musical.
- Operaciones del proveedor multimedia en hilo MTA dedicado, fuera del hilo UI.
- Batería cada 30 segundos; detección de pantalla completa cada 750 ms.
- Reloj alineado al siguiente minuto; sin bucle de renderizado continuo.
- Sin fuentes remotas, administrador, hooks globales, ejecución de comandos desde la interfaz ni modificación del shell.
- CSP restringida a recursos locales, IPC y portadas raster como datos; carátulas limitadas a 2 MiB.
- Canvas nativo fijo de 600×320 lógicos. El hover anima solo la superficie y las capas CSS durante 460 ms; una región Win32 ajusta el recorte/interacción al estado compacto o expandido, sin saltos del viewport ni sondeo por frame.
- Desenfoque del escritorio mediante `Windows.UI.Composition.CreateHostBackdropBrush`, por debajo de WebView2 y recortado a la silueta de la isla. No usa capturas de pantalla ni `backdrop-filter` de CSS. Requiere los efectos de transparencia de Windows habilitados; la vista previa web no reproduce este efecto nativo.

Con el color predeterminado y el desenfoque desactivado, la superficie y sus hombros son negro puro `#000000`, sin iluminación gris interna; el resto es transparente. Al activar el desenfoque, el color se vuelve translúcido sobre el escritorio desenfocado. La apertura y el cierre se pueden invertir sin reiniciar la geometría. Las animaciones se desactivan con la preferencia del sistema de movimiento reducido. La memoria real incluye los procesos WebView2; el tamaño del JavaScript no es una medida de consumo.

## Continuidad

Consultar [CONTINUIDAD.md](CONTINUIDAD.md) antes de modificar el proyecto: decisiones del usuario, contratos, incidencias y resultados de verificación. `package-lock.json` y `src-tauri/Cargo.lock` fijan las dependencias resueltas; deben conservarse.
