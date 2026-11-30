/* Puente en C sobre la API de libjxl. Expone cuatro operaciones con tipos simples, para
 * que el lado Rust no tenga que copiar las estructuras de libjxl (que cambian entre
 * versiones). Toda memoria devuelta se libera con `cj_liberar`.
 *
 * Los codigos de error son los de `Fallo` en lib.rs. */

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "jxl/decode.h"
#include "jxl/encode.h"

enum {
    CJ_OK = 0,
    CJ_SIN_MEMORIA = 1,
    CJ_ENTRADA_INVALIDA = 2,
    CJ_SIN_JPEG = 3,
    CJ_FALLO_INTERNO = 4,
};

/* Reserva con crecimiento: el codificador escribe por trozos. */
typedef struct {
    uint8_t *datos;
    size_t capacidad;
    size_t usado;
} Salida;

static int salida_reservar(Salida *s, size_t capacidad) {
    uint8_t *nuevo = (uint8_t *)realloc(s->datos, capacidad);
    if (!nuevo) return 0;
    s->datos = nuevo;
    s->capacidad = capacidad;
    return 1;
}

void cj_liberar(uint8_t *p) { free(p); }

/* Saca de `enc` todo lo codificado. */
static int recoger_salida(JxlEncoder *enc, Salida *s) {
    JxlEncoderStatus estado;
    do {
        if (s->usado == s->capacidad) {
            size_t nueva = s->capacidad ? s->capacidad * 2 : 256 * 1024;
            if (!salida_reservar(s, nueva)) return CJ_SIN_MEMORIA;
        }
        uint8_t *siguiente = s->datos + s->usado;
        size_t libre = s->capacidad - s->usado;
        estado = JxlEncoderProcessOutput(enc, &siguiente, &libre);
        s->usado = s->capacidad - libre;
    } while (estado == JXL_ENC_NEED_MORE_OUTPUT);
    return estado == JXL_ENC_SUCCESS ? CJ_OK : CJ_FALLO_INTERNO;
}

static int error_del_codificador(JxlEncoder *enc) {
    switch (JxlEncoderGetError(enc)) {
        case JXL_ENC_ERR_OOM: return CJ_SIN_MEMORIA;
        case JXL_ENC_ERR_BAD_INPUT: return CJ_ENTRADA_INVALIDA;
        case JXL_ENC_ERR_JBRD: return CJ_ENTRADA_INVALIDA;
        default: return CJ_FALLO_INTERNO;
    }
}

/* Entrega lo codificado al llamante o informa del error. */
static int terminar_codificacion(JxlEncoder *enc, Salida *s, uint8_t **salida,
                                 size_t *salida_n) {
    int codigo = recoger_salida(enc, s);
    if (codigo == CJ_OK) {
        *salida = s->datos;
        *salida_n = s->usado;
        s->datos = NULL;
    } else if (codigo == CJ_FALLO_INTERNO) {
        codigo = error_del_codificador(enc);
    }
    return codigo;
}

/* JPEG -> JXL sin perdida, con los datos para reconstruir el JPEG byte a byte. */
int cj_transcodificar_jpeg(const uint8_t *jpeg, size_t n, int esfuerzo,
                           uint8_t **salida, size_t *salida_n) {
    *salida = NULL;
    *salida_n = 0;
    JxlEncoder *enc = JxlEncoderCreate(NULL);
    if (!enc) return CJ_SIN_MEMORIA;

    int codigo = CJ_FALLO_INTERNO;
    Salida s = {NULL, 0, 0};
    /* El contenedor hace falta para guardar los datos de reconstruccion (caja jbrd). */
    if (JxlEncoderUseContainer(enc, JXL_TRUE) != JXL_ENC_SUCCESS) goto fin;
    if (JxlEncoderStoreJPEGMetadata(enc, JXL_TRUE) != JXL_ENC_SUCCESS) goto fin;

    JxlEncoderFrameSettings *ajustes = JxlEncoderFrameSettingsCreate(enc, NULL);
    if (!ajustes) goto fin;
    if (JxlEncoderFrameSettingsSetOption(ajustes, JXL_ENC_FRAME_SETTING_EFFORT, esfuerzo) !=
        JXL_ENC_SUCCESS)
        goto fin;
    if (JxlEncoderAddJPEGFrame(ajustes, jpeg, n) != JXL_ENC_SUCCESS) {
        codigo = error_del_codificador(enc);
        goto fin;
    }
    JxlEncoderCloseInput(enc);

    codigo = terminar_codificacion(enc, &s, salida, salida_n);
fin:
    free(s.datos);
    JxlEncoderDestroy(enc);
    return codigo;
}

/* Pixeles (gris, gris y alfa, RGB o RGBA de 8 bits, sRGB) -> JXL sin perdida. */
int cj_codificar_pixeles(const uint8_t *pixeles, uint32_t ancho, uint32_t alto,
                         uint32_t canales, int esfuerzo, uint8_t **salida,
                         size_t *salida_n) {
    *salida = NULL;
    *salida_n = 0;
    if (canales < 1 || canales > 4) return CJ_ENTRADA_INVALIDA;

    JxlEncoder *enc = JxlEncoderCreate(NULL);
    if (!enc) return CJ_SIN_MEMORIA;

    int codigo = CJ_FALLO_INTERNO;
    Salida s = {NULL, 0, 0};

    JxlBasicInfo info;
    JxlEncoderInitBasicInfo(&info);
    info.xsize = ancho;
    info.ysize = alto;
    info.bits_per_sample = 8;
    info.exponent_bits_per_sample = 0;
    info.num_color_channels = canales >= 3 ? 3 : 1;
    info.alpha_bits = (canales == 2 || canales == 4) ? 8 : 0;
    info.num_extra_channels = info.alpha_bits ? 1 : 0;
    /* Sin perdida hay que guardar los pixeles tal cual, en su propio perfil. */
    info.uses_original_profile = JXL_TRUE;
    if (JxlEncoderSetBasicInfo(enc, &info) != JXL_ENC_SUCCESS) goto fin;

    JxlColorEncoding color;
    JxlColorEncodingSetToSRGB(&color, info.num_color_channels == 1 ? JXL_TRUE : JXL_FALSE);
    if (JxlEncoderSetColorEncoding(enc, &color) != JXL_ENC_SUCCESS) goto fin;

    JxlEncoderFrameSettings *ajustes = JxlEncoderFrameSettingsCreate(enc, NULL);
    if (!ajustes) goto fin;
    if (JxlEncoderSetFrameLossless(ajustes, JXL_TRUE) != JXL_ENC_SUCCESS) goto fin;
    if (JxlEncoderFrameSettingsSetOption(ajustes, JXL_ENC_FRAME_SETTING_EFFORT, esfuerzo) !=
        JXL_ENC_SUCCESS)
        goto fin;

    JxlPixelFormat formato = {canales, JXL_TYPE_UINT8, JXL_NATIVE_ENDIAN, 0};
    size_t bytes = (size_t)ancho * alto * canales;
    if (JxlEncoderAddImageFrame(ajustes, &formato, pixeles, bytes) != JXL_ENC_SUCCESS) {
        codigo = error_del_codificador(enc);
        goto fin;
    }
    JxlEncoderCloseInput(enc);

    codigo = terminar_codificacion(enc, &s, salida, salida_n);
fin:
    free(s.datos);
    JxlEncoderDestroy(enc);
    return codigo;
}

/* JXL -> pixeles RGBA de 8 bits (la primera imagen, si fuera una animacion). */
int cj_decodificar(const uint8_t *jxl, size_t n, uint8_t **rgba, uint32_t *ancho,
                   uint32_t *alto) {
    *rgba = NULL;
    *ancho = 0;
    *alto = 0;
    JxlDecoder *dec = JxlDecoderCreate(NULL);
    if (!dec) return CJ_SIN_MEMORIA;

    int codigo = CJ_FALLO_INTERNO;
    uint8_t *pixeles = NULL;
    if (JxlDecoderSubscribeEvents(dec, JXL_DEC_BASIC_INFO | JXL_DEC_FULL_IMAGE) != JXL_DEC_SUCCESS)
        goto fin;
    if (JxlDecoderSetInput(dec, jxl, n) != JXL_DEC_SUCCESS) goto fin;
    JxlDecoderCloseInput(dec);

    JxlPixelFormat formato = {4, JXL_TYPE_UINT8, JXL_NATIVE_ENDIAN, 0};
    for (;;) {
        JxlDecoderStatus estado = JxlDecoderProcessInput(dec);
        if (estado == JXL_DEC_BASIC_INFO) {
            JxlBasicInfo info;
            if (JxlDecoderGetBasicInfo(dec, &info) != JXL_DEC_SUCCESS) goto fin;
            *ancho = info.xsize;
            *alto = info.ysize;
        } else if (estado == JXL_DEC_NEED_IMAGE_OUT_BUFFER) {
            size_t bytes;
            if (JxlDecoderImageOutBufferSize(dec, &formato, &bytes) != JXL_DEC_SUCCESS) goto fin;
            free(pixeles);
            pixeles = (uint8_t *)malloc(bytes);
            if (!pixeles) { codigo = CJ_SIN_MEMORIA; goto fin; }
            if (JxlDecoderSetImageOutBuffer(dec, &formato, pixeles, bytes) != JXL_DEC_SUCCESS)
                goto fin;
        } else if (estado == JXL_DEC_FULL_IMAGE || estado == JXL_DEC_SUCCESS) {
            break;
        } else {
            /* Error o archivo cortado (NEED_MORE_INPUT con toda la entrada dada). */
            codigo = CJ_ENTRADA_INVALIDA;
            goto fin;
        }
    }
    if (!pixeles) { codigo = CJ_ENTRADA_INVALIDA; goto fin; }
    *rgba = pixeles;
    pixeles = NULL;
    codigo = CJ_OK;
fin:
    free(pixeles);
    JxlDecoderDestroy(dec);
    return codigo;
}

/* JXL -> el JPEG original, byte a byte, si el JXL lleva los datos de reconstruccion.
 * Si no los lleva, devuelve CJ_SIN_JPEG. */
int cj_reconstruir_jpeg(const uint8_t *jxl, size_t n, uint8_t **jpeg, size_t *jpeg_n) {
    *jpeg = NULL;
    *jpeg_n = 0;
    JxlDecoder *dec = JxlDecoderCreate(NULL);
    if (!dec) return CJ_SIN_MEMORIA;

    int codigo = CJ_FALLO_INTERNO;
    Salida s = {NULL, 0, 0};
    int hay_jpeg = 0;
    if (JxlDecoderSubscribeEvents(dec, JXL_DEC_JPEG_RECONSTRUCTION | JXL_DEC_FULL_IMAGE) !=
        JXL_DEC_SUCCESS)
        goto fin;
    if (JxlDecoderSetInput(dec, jxl, n) != JXL_DEC_SUCCESS) goto fin;
    JxlDecoderCloseInput(dec);

    for (;;) {
        JxlDecoderStatus estado = JxlDecoderProcessInput(dec);
        if (estado == JXL_DEC_JPEG_RECONSTRUCTION) {
            hay_jpeg = 1;
            /* Un JPEG suele ocupar algo mas que su JXL. */
            if (!salida_reservar(&s, n + n / 2 + 64 * 1024)) { codigo = CJ_SIN_MEMORIA; goto fin; }
            if (JxlDecoderSetJPEGBuffer(dec, s.datos, s.capacidad) != JXL_DEC_SUCCESS) goto fin;
        } else if (estado == JXL_DEC_JPEG_NEED_MORE_OUTPUT) {
            size_t libre = JxlDecoderReleaseJPEGBuffer(dec);
            s.usado = s.capacidad - libre;
            if (!salida_reservar(&s, s.capacidad * 2)) { codigo = CJ_SIN_MEMORIA; goto fin; }
            if (JxlDecoderSetJPEGBuffer(dec, s.datos + s.usado, s.capacidad - s.usado) !=
                JXL_DEC_SUCCESS)
                goto fin;
        } else if (estado == JXL_DEC_NEED_IMAGE_OUT_BUFFER) {
            /* Pide pixeles: no lleva datos de reconstruccion (si los lleva, libjxl no
             * pasa por aqui). */
            codigo = hay_jpeg ? CJ_FALLO_INTERNO : CJ_SIN_JPEG;
            goto fin;
        } else if (estado == JXL_DEC_FULL_IMAGE || estado == JXL_DEC_SUCCESS) {
            break;
        } else {
            codigo = CJ_ENTRADA_INVALIDA;
            goto fin;
        }
    }
    if (!hay_jpeg) { codigo = CJ_SIN_JPEG; goto fin; }
    size_t libre = JxlDecoderReleaseJPEGBuffer(dec);
    s.usado = s.capacidad - libre;
    *jpeg = s.datos;
    *jpeg_n = s.usado;
    s.datos = NULL;
    codigo = CJ_OK;
fin:
    free(s.datos);
    JxlDecoderDestroy(dec);
    return codigo;
}
