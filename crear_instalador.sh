#!/bin/sh
# Crea los instaladores de Linux del lector, para dárselos a otra persona:
#
#   - un .deb, para Debian, Ubuntu, Mint y derivadas (doble clic o `sudo apt install ./x.deb`);
#   - un AppImage, que vale en cualquier distribución: se descarga, se le da permiso de
#     ejecución y se abre, sin instalar nada.
#
# Salen en target/instalador-linux. Hay que ejecutarlo en Linux (compila allí).
# Hace falta lo mismo que para compilar la app (ver README); para el .deb, `dpkg-deb`
# (viene con Debian y Ubuntu); para el AppImage, `curl` y conexión, para bajar appimagetool.
#
# La versión del instalador va sin la pestaña personal "Fuentes" de Novedades, aunque
# exista src/fuentes.rs.
#
# Uso: sh crear_instalador.sh [deb|appimage]     (sin nada, crea los dos)
#
# Para usar un programa ya compilado en vez de compilar: LECTOR_BINARIO=/ruta/comic-app

set -e
cd "$(dirname "$0")"

formato="${1:-todos}"
case "$formato" in
    todos|deb|appimage) ;;
    *) echo "Uso: sh crear_instalador.sh [deb|appimage]" >&2; exit 1 ;;
esac

version="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -n 1)"
if [ -z "$version" ]; then
    echo "No se encuentra la versión en Cargo.toml" >&2
    exit 1
fi

if [ -n "$LECTOR_BINARIO" ]; then
    binario="$LECTOR_BINARIO"
else
    echo "Compilando la versión final sin la pestaña Fuentes (la primera vez tarda unos minutos)..."
    LECTOR_SIN_FUENTES=1 cargo build --release -p comic-app
    binario="target/release/comic-app"
fi
if [ ! -f "$binario" ]; then
    echo "No existe el programa compilado: $binario" >&2
    exit 1
fi

salida="target/instalador-linux"
trabajo="$salida/trabajo"
rm -rf "$trabajo"
mkdir -p "$trabajo"

# La entrada del menú de aplicaciones. El nombre del archivo coincide con el `app_id` de
# la ventana (`lector-comics`): así el escritorio asocia la ventana abierta con su icono.
escribir_entrada() {
    cat > "$1" <<FIN
[Desktop Entry]
Type=Application
Name=Lector de cómics
Comment=Lee y organiza tus cómics
Exec=lector-comics %f
Icon=lector-comics
Terminal=false
Categories=Graphics;Viewer;
MimeType=application/vnd.comicbook+zip;application/vnd.comicbook-rar;application/x-cbz;application/x-cbr;application/x-cb7;application/x-cbt;
StartupWMClass=lector-comics
FIN
}

crear_deb() {
    if ! command -v dpkg-deb >/dev/null 2>&1; then
        echo "Para crear el .deb hace falta dpkg-deb (en Debian y Ubuntu ya viene)." >&2
        return 1
    fi
    arquitectura="$(dpkg --print-architecture)"
    raiz="$trabajo/deb"

    install -Dm755 "$binario" "$raiz/usr/bin/lector-comics"
    install -Dm644 assets/icono.png "$raiz/usr/share/icons/hicolor/256x256/apps/lector-comics.png"
    mkdir -p "$raiz/usr/share/applications" "$raiz/DEBIAN"
    escribir_entrada "$raiz/usr/share/applications/lector-comics.desktop"
    chmod 644 "$raiz/usr/share/applications/lector-comics.desktop"
    chmod 755 "$raiz/DEBIAN"

    # Lo que pide en tiempo de ejecución: la biblioteca de C y la de C++ (libjxl). Los
    # selectores de archivos usan el portal del escritorio, que casi todos traen.
    cat > "$raiz/DEBIAN/control" <<FIN
Package: lector-comics
Version: $version
Section: graphics
Priority: optional
Architecture: $arquitectura
Maintainer: Lector de comics <lector-comics@localhost>
Depends: libc6, libstdc++6, libgcc-s1
Recommends: xdg-desktop-portal
Description: Lector de cómics con biblioteca
 Lee CBZ, CBR, CB7, CBT y carpetas de imágenes, organiza los cómics en series,
 recuerda por qué página vas y avisa de las novedades.
FIN

    archivo="$salida/lector-comics_${version}_${arquitectura}.deb"
    dpkg-deb --root-owner-group --build "$raiz" "$archivo" >/dev/null
    echo "Creado: $archivo"
}

crear_appimage() {
    if ! command -v curl >/dev/null 2>&1; then
        echo "Para crear el AppImage hace falta curl (para bajar appimagetool)." >&2
        return 1
    fi
    maquina="$(uname -m)"
    raiz="$trabajo/LectorComics.AppDir"

    install -Dm755 "$binario" "$raiz/usr/bin/lector-comics"
    install -Dm644 assets/icono.png "$raiz/lector-comics.png"
    escribir_entrada "$raiz/lector-comics.desktop"
    cat > "$raiz/AppRun" <<'FIN'
#!/bin/sh
aqui="$(dirname "$(readlink -f "$0")")"
exec "$aqui/usr/bin/lector-comics" "$@"
FIN
    chmod 755 "$raiz/AppRun"

    herramienta="$salida/appimagetool-$maquina.AppImage"
    if [ ! -x "$herramienta" ]; then
        echo "Bajando appimagetool..."
        curl -fL --retry 3 -o "$herramienta" \
            "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-$maquina.AppImage"
        chmod +x "$herramienta"
    fi

    archivo="$salida/Lector-de-comics-$version-$maquina.AppImage"
    # `--appimage-extract-and-run` evita necesitar FUSE solo para crearlo.
    ARCH="$maquina" "$herramienta" --appimage-extract-and-run "$raiz" "$archivo" >/dev/null
    chmod +x "$archivo"
    echo "Creado: $archivo"
}

if [ "$formato" = "todos" ] || [ "$formato" = "deb" ]; then
    crear_deb
fi
if [ "$formato" = "todos" ] || [ "$formato" = "appimage" ]; then
    crear_appimage
fi

rm -rf "$trabajo"
