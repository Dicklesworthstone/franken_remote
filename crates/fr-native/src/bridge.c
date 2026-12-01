#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
/* The only C ABI boundary for the Linux CPU-staging media path. */
#include "x11_connection.h"
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#include <limits.h>
#include <errno.h>
#include <poll.h>
#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <libavcodec/avcodec.h>
#include <libavutil/opt.h>
#include <libavutil/hwcontext.h>
#include <libswscale/swscale.h>

/* Positive results are progress, negative results are bounded categories. */
enum { FR_OK=0, FR_AGAIN=1, FR_EOF=2, FR_INVALID=-1, FR_UNAVAILABLE=-2,
       FR_MEMORY=-3, FR_CODEC=-4, FR_GEOMETRY=-5, FR_DISPLAY=-6, FR_OBSERVATION=-7 };
static int result(int r) {
    if (r >= 0) return FR_OK;
    if (r == AVERROR(EAGAIN)) return FR_AGAIN;
    if (r == AVERROR_EOF) return FR_EOF;
    if (r == AVERROR(ENOMEM)) return FR_MEMORY;
    return FR_CODEC;
}
static int geometry(int w, int h) {
    return w >= 16 && h >= 16 && w <= 8192 && h <= 8192 &&
           (int64_t)w*h <= 16777216 && !(w&1) && !(h&1);
}
static int bgra_buffer(int w,int h, size_t len) {
    return geometry(w,h) && len == (size_t)w*(size_t)h*4;
}
void fr_native_quiet(void) { av_log_set_level(AV_LOG_QUIET); }
uint32_t fr_native_avcodec_version(void) { return avcodec_version(); }
uint32_t fr_native_compiled_avcodec_version(void) { return LIBAVCODEC_VERSION_INT; }

typedef struct {
    AVCodecContext *ctx;
    AVFrame *input, *source;
    AVPacket *packet;
    struct SwsContext *scale;
    AVBufferRef *device, *frames;
    int have_packet, draining, hardware;
    int source_w, source_h;
} FrEncoder;
void fr_encoder_free(FrEncoder *e) {
    if (!e) return;
    av_packet_free(&e->packet); av_frame_free(&e->input); av_frame_free(&e->source);
    avcodec_free_context(&e->ctx); sws_freeContext(e->scale);
    av_buffer_unref(&e->frames); av_buffer_unref(&e->device); free(e);
}
/* Four slice threads (they apply to sws_scale_frame only): a 1080p
 * BGRA->YUV420P conversion took 9.6 ms on ts2 single-threaded, 3.4 with four. */
static struct SwsContext *bgra_scaler(int source_w,int source_h,int w,int h,enum AVPixelFormat dst) {
    struct SwsContext *s=sws_alloc_context();
    if (!s) return NULL;
    if (av_opt_set_int(s,"srcw",source_w,0)<0 || av_opt_set_int(s,"srch",source_h,0)<0 ||
        av_opt_set_int(s,"src_format",AV_PIX_FMT_BGRA,0)<0 ||
        av_opt_set_int(s,"dstw",w,0)<0 || av_opt_set_int(s,"dsth",h,0)<0 ||
        av_opt_set_int(s,"dst_format",dst,0)<0 ||
        av_opt_set_int(s,"sws_flags",(w==source_w && h==source_h)?SWS_FAST_BILINEAR:SWS_AREA,0)<0 ||
        av_opt_set_int(s,"threads",4,0)<0 || sws_init_context(s,NULL,NULL)<0) {
        sws_freeContext(s); return NULL;
    }
    return s;
}
/* The caller owns the pixels for the duration of one send. */
static void borrowed(void *opaque,uint8_t *data) { (void)opaque; (void)data; }
static int qualified_level(int level) {
    switch (level) {
        case 0: case 30: case 60: case 63: case 90: case 93: case 120:
        case 123: case 150: case 153: case 156: case 180: case 183: case 186: return 1;
        default: return 0;
    }
}
/* NVENC's SPS signals the peak rate and buffer capacity in HRD. Keep that
 * original envelope on reopen; varying the average alone does not request a
 * new decoder configuration. x265 keeps its 200 ms VBV at the current target. */
static void configure_rate(AVCodecContext *c,int backend,int bitrate,int opening_bitrate) {
    c->bit_rate=bitrate;
    if (backend!=1) {
        int peak=backend==0?opening_bitrate:bitrate;
        c->rc_max_rate=peak;
        c->rc_buffer_size=peak/5;
    }
}
int fr_encoder_new(int backend,int source_w,int source_h,int w,int h,int fps,int bitrate,int opening_bitrate,int gop,int level_idc,FrEncoder **out) {
    if (!out) return FR_INVALID; *out=NULL;
    if (!geometry(source_w,source_h) || w>source_w || h>source_h) return FR_INVALID;
    if (!geometry(w,h) || fps<1 || fps>240 || bitrate<10000 || bitrate>opening_bitrate || opening_bitrate>200000000 || gop<1 || gop>14400) return FR_INVALID;
    if (!qualified_level(level_idc) || (level_idc && backend!=0 && backend!=2)) return FR_INVALID;
    const char *name = backend==0?"hevc_nvenc":backend==1?"hevc_vaapi":backend==2?"libx265":NULL;
    if (!name) return FR_INVALID;
    const AVCodec *codec=avcodec_find_encoder_by_name(name);
    if (!codec || codec->id!=AV_CODEC_ID_HEVC) return FR_UNAVAILABLE;
    FrEncoder *e=calloc(1,sizeof(*e)); if (!e) return FR_MEMORY;
    e->ctx=avcodec_alloc_context3(codec); e->input=av_frame_alloc(); e->packet=av_packet_alloc();
    e->source=av_frame_alloc();
    if (!e->ctx || !e->input || !e->packet || !e->source) { fr_encoder_free(e); return FR_MEMORY; }
    AVCodecContext *c=e->ctx; c->width=w; c->height=h;
    c->time_base=(AVRational){1,fps}; c->framerate=(AVRational){fps,1};
    configure_rate(c,backend,bitrate,opening_bitrate);
    c->gop_size=gop; c->max_b_frames=0;
    /* hevc_nvenc reads any explicit refs as a multiple-reference-frame request
     * and Pascal-class NVENC refuses it ("No capable devices found"); its
     * low-latency P1/ULL profile already uses one reference. */
    if (backend!=0) c->refs=1;
    c->thread_count=1; c->flags|=AV_CODEC_FLAG_LOW_DELAY;
    c->color_primaries=AVCOL_PRI_BT709; c->color_trc=AVCOL_TRC_BT709;
    c->colorspace=AVCOL_SPC_BT709; c->color_range=AVCOL_RANGE_MPEG;
    enum AVPixelFormat sw=backend==1?AV_PIX_FMT_NV12:AV_PIX_FMT_YUV420P;
    c->pix_fmt=sw; e->hardware=backend!=2;
    if (backend==1) {
        if (av_hwdevice_ctx_create(&e->device,AV_HWDEVICE_TYPE_VAAPI,NULL,NULL,0)<0) { fr_encoder_free(e); return FR_UNAVAILABLE; }
        e->frames=av_hwframe_ctx_alloc(e->device);
        if (!e->frames) { fr_encoder_free(e); return FR_MEMORY; }
        AVHWFramesContext *f=(AVHWFramesContext *)e->frames->data;
        f->format=AV_PIX_FMT_VAAPI; f->sw_format=sw; f->width=w; f->height=h; f->initial_pool_size=4;
        if (av_hwframe_ctx_init(e->frames)<0) { fr_encoder_free(e); return FR_UNAVAILABLE; }
        c->hw_frames_ctx=av_buffer_ref(e->frames);
        if (!c->hw_frames_ctx) { fr_encoder_free(e); return FR_MEMORY; }
        c->pix_fmt=AV_PIX_FMT_VAAPI;
    }
    AVDictionary *opts=NULL;
    av_dict_set(&opts,"profile","main",0);
    if (backend==0) {
        /* hevc_nvenc's level option uses the bitstream's numeric level_idc.
         * Pin the original admitted level across rate cuts/recovery: automatic
         * level selection can otherwise change the decoder parameter sets. */
        if (level_idc && av_dict_set_int(&opts,"level",level_idc,0)<0) {
            av_dict_free(&opts); fr_encoder_free(e); return FR_MEMORY;
        }
        av_dict_set(&opts,"preset","p1",0); av_dict_set(&opts,"tune","ull",0);
        av_dict_set(&opts,"zerolatency","1",0); av_dict_set(&opts,"rc-lookahead","0",0);
        av_dict_set(&opts,"forced-idr","1",0); av_dict_set(&opts,"delay","0",0);
    } else if (backend==2) {
        /* Four wavefront threads within ONE picture (frame-threads=1 adds no
         * picture delay). Single-threaded, a 1080p P picture took 28 ms
         * (desktop) and 59 ms (busy) on ts2, past a 30 fps interval; with 4
         * threads 12 and 21 ms; busy pictures were about 3% larger. */
        char params[256], level[24]="";
        /* Only a level already admitted from this source's actual bitstream is
         * supplied on software rate changes. Auto-level can otherwise change
         * VPS/SPS when only bitrate falls. Rust still compares EVERY original
         * parameter-set byte before releasing the new IDR. */
        if (level_idc) snprintf(level,sizeof(level),":level-idc=%d.%d",level_idc/30,(level_idc%30)/3);
        /* A small positive AQ strength keeps per-frame ROI offsets enabled
         * without the normal AQ redistribution. Zero disables ROI in x265.
         * Ordinary frames carry zero offsets; one admitted settle refinement
         * uses -6 QP, still under this encoder's original bitrate and VBV.
         * Ultrafast's diamond search misses scrolls and drags beyond about
         * 32 px per picture, which a 30 fps stream reaches at ordinary fling
         * speed. UMH finds them; see docs/video-rate-controls.md. */
        int written=snprintf(params,sizeof(params),"bframes=0:rc-lookahead=0:ref=1:keyint=%d:min-keyint=%d:scenecut=0:open-gop=0:repeat-headers=1:aud=1:pools=4:frame-threads=1:log-level=error:aq-mode=1:aq-strength=0.01:me=umh:merange=64%s",gop,gop,level);
        if (written<0 || (size_t)written>=sizeof(params)) { av_dict_free(&opts); fr_encoder_free(e); return FR_INVALID; }
        av_dict_set(&opts,"preset","ultrafast",0); av_dict_set(&opts,"tune","zerolatency",0);
        av_dict_set(&opts,"x265-params",params,0); av_dict_set(&opts,"forced-idr","1",0);
    }
    int r=avcodec_open2(c,codec,&opts), unused=av_dict_count(opts); av_dict_free(&opts);
    if (r<0 || unused || (backend==0 && level_idc && (c->bit_rate!=bitrate ||
            c->rc_max_rate!=opening_bitrate || c->rc_buffer_size!=opening_bitrate/5))) {
        fr_encoder_free(e); return FR_UNAVAILABLE;
    }
    e->input->format=sw; e->input->width=w; e->input->height=h;
    e->input->color_primaries=c->color_primaries; e->input->color_trc=c->color_trc;
    e->input->colorspace=c->colorspace; e->input->color_range=c->color_range;
    if (av_frame_get_buffer(e->input,32)<0) { fr_encoder_free(e); return FR_MEMORY; }
    /* Fit during the required BGRA -> YUV conversion, preserving the full
     * selected monitor in the caller for exact damage/unchanged checks. */
    e->source_w=source_w; e->source_h=source_h;
    if (source_w!=w || source_h!=h) {
        /* A packed Rust frame ends at its last pixel. The resampling kernels
         * may read padding beyond the source plane. Keep one aligned, padded
         * source frame for this encoder, including across ordinary sends. */
        e->source->format=AV_PIX_FMT_BGRA;
        e->source->width=source_w; e->source->height=source_h;
        if (av_frame_get_buffer(e->source,32)<0) { fr_encoder_free(e); return FR_MEMORY; }
        memset(e->source->buf[0]->data,0,e->source->buf[0]->size);
    }
    e->scale=bgra_scaler(source_w,source_h,w,h,sw);
    if (!e->scale || sws_setColorspaceDetails(e->scale,sws_getCoefficients(SWS_CS_ITU709),1,sws_getCoefficients(SWS_CS_ITU709),0,0,1<<16,1<<16)<0) { fr_encoder_free(e); return FR_CODEC; }
    *out=e; return FR_OK;
}
int fr_encoder_send(FrEncoder *e,const uint8_t *bgra,size_t len,int64_t pts,int idr,int refine) {
    if (!e || !bgra || pts<0 || e->draining || !bgra_buffer(e->source_w,e->source_h,len)) return FR_INVALID;
    if ((refine!=0 && refine!=1) || (refine && (idr || e->hardware))) return FR_INVALID;
    if (av_frame_make_writable(e->input)<0) return FR_MEMORY;
    AVFrame *src=e->source;
    int fitted=e->source_w!=e->ctx->width || e->source_h!=e->ctx->height;
    if (fitted) {
        /* Only this synchronous scaler sees src. sws_frame_end releases its
         * reference before the next call, so the owned buffer is reusable. */
        if (!av_frame_is_writable(src)) return FR_CODEC;
        size_t row=(size_t)e->source_w*4;
        for (int y=0;y<e->source_h;y++)
            memcpy(src->data[0]+(size_t)y*src->linesize[0],bgra+(size_t)y*row,row);
    } else {
        /* Preserve the native-size conversion's borrowed source. */
        src->format=AV_PIX_FMT_BGRA; src->width=e->source_w; src->height=e->source_h;
        src->buf[0]=av_buffer_create((uint8_t *)bgra,len,borrowed,NULL,AV_BUFFER_FLAG_READONLY);
        if (!src->buf[0]) return FR_MEMORY;
        src->data[0]=(uint8_t *)bgra; src->linesize[0]=e->source_w*4;
    }
    int scaled=sws_scale_frame(e->scale,e->input,src);
    /* A failed frame_start may already retain this caller's source. End even
       partial setup before the borrowed BGRA lifetime returns to Rust. */
    sws_frame_end(e->scale);
    if (!fitted) av_frame_unref(src);
    if (scaled<0) return FR_CODEC;
    e->input->pts=pts; e->input->pict_type=idr?AV_PICTURE_TYPE_I:AV_PICTURE_TYPE_NONE;
    if (!e->hardware) {
        /* x265 allocates a recycled frame's quant-offset array only when that
         * frame is created. Supplying ROI for the first time after startup can
         * memcpy into NULL (x265 3.5). Supply a bounded zero-offset full-frame
         * ROI from the FIRST submission, and replace it on every later frame.
         * FFmpeg refs side data with the submitted frame; removing our ref on
         * the next send cannot free a codec-owned copy. Its temporary 16x16
         * offset map is <260 KiB at the admitted 16-megapixel ceiling. */
        av_frame_remove_side_data(e->input,AV_FRAME_DATA_REGIONS_OF_INTEREST);
        AVFrameSideData *sd=av_frame_new_side_data(e->input,AV_FRAME_DATA_REGIONS_OF_INTEREST,sizeof(AVRegionOfInterest));
        if (!sd) return FR_MEMORY;
        AVRegionOfInterest *roi=(AVRegionOfInterest *)sd->data;
        roi->self_size=sizeof(*roi); roi->top=0; roi->bottom=e->ctx->height;
        roi->left=0; roi->right=e->ctx->width;
        roi->qoffset=(AVRational){refine?-6:0,51};
    }
    if (e->frames) {
        AVFrame *gpu=av_frame_alloc(); if (!gpu) return FR_MEMORY;
        int r=av_hwframe_get_buffer(e->frames,gpu,0);
        if (r>=0) r=av_hwframe_transfer_data(gpu,e->input,0);
        if (r>=0) r=av_frame_copy_props(gpu,e->input);
        if (r>=0) r=avcodec_send_frame(e->ctx,gpu);
        av_frame_free(&gpu); return result(r);
    }
    return result(avcodec_send_frame(e->ctx,e->input));
}
int fr_encoder_drain(FrEncoder *e) {
    if (!e) return FR_INVALID;
    if (e->draining) return FR_OK;
    int r=avcodec_send_frame(e->ctx,NULL); if (r>=0) e->draining=1; return result(r);
}
int fr_encoder_peek(FrEncoder *e,size_t *len,int64_t *pts) {
    if (!e || !len || !pts) return FR_INVALID;
    if (!e->have_packet) {
        int r=avcodec_receive_packet(e->ctx,e->packet); if (r<0) return result(r);
        e->have_packet=1;
    }
    if (e->packet->size<=0 || e->packet->pts<0) return FR_CODEC;
    *len=(size_t)e->packet->size; *pts=e->packet->pts; return FR_OK;
}
int fr_encoder_take(FrEncoder *e,uint8_t *dst,size_t len) {
    if (!e || !dst || !e->have_packet || len!=(size_t)e->packet->size) return FR_INVALID;
    memcpy(dst,e->packet->data,len); av_packet_unref(e->packet); e->have_packet=0; return FR_OK;
}

typedef struct { AVCodecContext *ctx; AVFrame *frame; struct SwsContext *scale; int w,h,have_frame,configured; } FrDecoder;
void fr_decoder_free(FrDecoder *d) {
    if (!d) return; avcodec_free_context(&d->ctx); av_frame_free(&d->frame); sws_freeContext(d->scale); free(d);
}
/* Pool preparation may run before TSYNC, but receives only bounded geometry.
   With no extradata, avcodec_open2 cannot parse remote parameter sets. The
   existing single-thread constructor still configures in its caller's sandbox. */
static int fr_decoder_create(int w,int h,int coded_w,int coded_h,int threads,
                             const uint8_t *configuration,size_t configuration_len,
                             FrDecoder **out) {
    if (!out) return FR_INVALID; *out=NULL;
    if (!geometry(w,h) || !geometry(coded_w,coded_h) || w>coded_w || h>coded_h) return FR_INVALID;
    if ((threads!=1 && threads!=4) ||
        (configuration && (configuration_len<23 || configuration_len>12326)) ||
        (!configuration && configuration_len)) return FR_INVALID;
    const AVCodec *codec=avcodec_find_decoder(AV_CODEC_ID_HEVC); if (!codec) return FR_UNAVAILABLE;
    FrDecoder *d=calloc(1,sizeof(*d)); if (!d) return FR_MEMORY;
    d->ctx=avcodec_alloc_context3(codec); d->frame=av_frame_alloc(); d->w=w; d->h=h;
    if (!d->ctx || !d->frame) { fr_decoder_free(d); return FR_MEMORY; }
    d->ctx->width=w; d->ctx->height=h; d->ctx->pix_fmt=AV_PIX_FMT_YUV420P;
    d->ctx->thread_count=threads; d->ctx->thread_type=FF_THREAD_SLICE;
    d->ctx->err_recognition=AV_EF_EXPLODE|AV_EF_CAREFUL; d->ctx->flags|=AV_CODEC_FLAG_LOW_DELAY;
    if (configuration) {
        /* Rust admits exact VPS/SPS/PPS before this boundary. FFmpeg owns the
           copy and requires zeroed SIMD padding for configuration-only input. */
        d->ctx->extradata=av_mallocz(configuration_len+AV_INPUT_BUFFER_PADDING_SIZE);
        if (!d->ctx->extradata) { fr_decoder_free(d); return FR_MEMORY; }
        memcpy(d->ctx->extradata,configuration,configuration_len);
        d->ctx->extradata_size=(int)configuration_len;
    }
    if (avcodec_open2(d->ctx,codec,NULL)<0) { fr_decoder_free(d); return FR_UNAVAILABLE; }
    /* FFmpeg can silently fall back when pool creation fails. The prepared
       path promises exactly four slice threads and no extra picture delay. */
    if (threads==4 && (d->ctx->thread_count!=4 ||
                      d->ctx->active_thread_type!=FF_THREAD_SLICE)) {
        fr_decoder_free(d); return FR_UNAVAILABLE;
    }
    /* max_pixels also checks SIMD-aligned rows in FFmpeg 6.1 ff_get_buffer.
       SPS coded pixels are NOT that allocation envelope: 1366 visible pixels
       need 1376 coded pixels but can need 1408 allocation pixels per row.
       Ask the selected ABI for its planar alignment instead of disabling the
       native cap or hardcoding a SIMD width. The Rust HEVC guard still checks
       exact coded/crop/profile/DPB limits before every avcodec_send_packet. */
    int allocation_w=coded_w, allocation_h=coded_h;
    avcodec_align_dimensions(d->ctx,&allocation_w,&allocation_h);
    if (allocation_w<coded_w || allocation_h<coded_h ||
        allocation_w-coded_w>256 || allocation_h-coded_h>256 ||
        allocation_w>8192 || allocation_h>8192 ||
        (int64_t)allocation_w*allocation_h>33554432) {
        fr_decoder_free(d); return FR_INVALID;
    }
    d->ctx->max_pixels=(int64_t)allocation_w*allocation_h;
    d->configured=configuration!=NULL;
    *out=d; return FR_OK;
}
int fr_decoder_new(int w,int h,int coded_w,int coded_h,const uint8_t *configuration,
                    size_t configuration_len,FrDecoder **out) {
    if (!configuration || configuration_len<23 || configuration_len>12326) {
        if (out) *out=NULL;
        return FR_INVALID;
    }
    return fr_decoder_create(w,h,coded_w,coded_h,1,configuration,configuration_len,out);
}
int fr_decoder_prepare(int w,int h,int coded_w,int coded_h,FrDecoder **out) {
    return fr_decoder_create(w,h,coded_w,coded_h,4,NULL,0,out);
}
int fr_decoder_configure(FrDecoder *d,const uint8_t *configuration,size_t length) {
    if (!d || d->configured!=0 || !configuration || length<23 || length>12326 ||
        configuration[0]!=1 || (configuration[21]&3)!=3) return FR_INVALID;
    /* Consume preparation before native work. A failed parse cannot be retried
       on an uncertain context. The Rust owner also consumes this capability.
       FFmpeg's HEVC decoder explicitly supports NEW_EXTRADATA (6.1 hevcdec.c).
       A fixed four-byte-length-prefixed AUD makes it parse the admitted hvcC
       inside confinement, without supplying any VCL picture or flushing. */
    d->configured=-1;
    AVPacket *p=av_packet_alloc();
    if (!p) return FR_MEMORY;
    static const uint8_t aud[]={0,0,0,3,0x46,0x01,0x50};
    int r=av_new_packet(p,sizeof(aud));
    if (r<0) { av_packet_free(&p); return result(r); }
    memcpy(p->data,aud,sizeof(aud));
    /* av_packet_new_side_data supplies zeroed native SIMD padding. */
    uint8_t *extra=av_packet_new_side_data(p,AV_PKT_DATA_NEW_EXTRADATA,length);
    if (!extra) { av_packet_free(&p); return FR_MEMORY; }
    memcpy(extra,configuration,length);
    r=avcodec_send_packet(d->ctx,p);
    av_packet_free(&p);
    if (r<0) return r==AVERROR(ENOMEM)?FR_MEMORY:FR_CODEC;
    /* Configured is distinct from decoded/presented. No output is expected
       from this metadata-only packet; an unexpected picture is a refusal. */
    r=avcodec_receive_frame(d->ctx,d->frame);
    if (r!=AVERROR(EAGAIN)) return r==AVERROR(ENOMEM)?FR_MEMORY:FR_CODEC;
    d->configured=1;
    return FR_OK;
}
int fr_decoder_send(FrDecoder *d,const uint8_t *bytes,size_t len,int64_t pts) {
    if (!d || d->configured!=1 || !bytes || !len || len>16777216 || pts<0) return FR_INVALID;
    AVPacket *p=av_packet_alloc(); if (!p) return FR_MEMORY;
    int r=av_new_packet(p,(int)len);
    if (r>=0) { /* av_new_packet supplies zeroed AV_INPUT_BUFFER_PADDING_SIZE bytes. */
        memcpy(p->data,bytes,len); p->pts=pts; p->dts=pts; r=avcodec_send_packet(d->ctx,p);
    }
    av_packet_free(&p); return result(r);
}
/* Both output modes complete the same real decode and validate the same
   frame. Reference-only work must never bypass native geometry/error checks. */
static int fr_decoder_output(FrDecoder *d) {
    if (!d || d->configured!=1) return FR_INVALID;
    if (!d->have_frame) { int r=avcodec_receive_frame(d->ctx,d->frame); if (r<0) return result(r); d->have_frame=1; }
    AVFrame *f=d->frame;
    if (f->width!=d->w || f->height!=d->h || f->format!=AV_PIX_FMT_YUV420P || f->pts<0 || f->decode_error_flags) return FR_GEOMETRY;
    return FR_OK;
}
static int fr_decoder_retire_output(FrDecoder *d,int64_t *pts) {
    *pts=d->frame->pts;
    /* Release ONLY the caller's output reference. avcodec retains its own DPB
       references for following predicted pictures. Never flush or skip decode. */
    av_frame_unref(d->frame); d->have_frame=0; return FR_OK;
}
int fr_decoder_receive_reference(FrDecoder *d,int64_t *pts) {
    if (!d || !pts) return FR_INVALID;
    int code=fr_decoder_output(d); if (code!=FR_OK) return code;
    /* No BGRA destination, swscale context, conversion, or presentation. */
    return fr_decoder_retire_output(d,pts);
}
int fr_decoder_receive(FrDecoder *d,uint8_t *out,size_t len,int64_t *pts) {
    if (!d || !out || !pts || !bgra_buffer(d->w,d->h,len)) return FR_INVALID;
    int code=fr_decoder_output(d); if (code!=FR_OK) return code;
    AVFrame *f=d->frame;
    /* FFmpeg 6.1's fast x86 converter can leave a partial eight-pixel tail
       unwritten, or write a sixteen-pixel SIMD group past an eight-aligned
       tight row (1368 pixels). Use the general converter unless the complete
       sixteen-pixel group fits: every visible pixel is written safely in this
       serial whole-frame call, without padding or a second BGRA copy. */
    int flags=SWS_FAST_BILINEAR|((d->w&15)?SWS_ACCURATE_RND:0);
    d->scale=sws_getCachedContext(d->scale,d->w,d->h,(enum AVPixelFormat)f->format,d->w,d->h,AV_PIX_FMT_BGRA,flags,NULL,NULL,NULL);
    if (!d->scale || sws_setColorspaceDetails(d->scale,sws_getCoefficients(SWS_CS_ITU709),0,sws_getCoefficients(SWS_CS_ITU709),1,0,1<<16,1<<16)<0) return FR_CODEC;
    uint8_t *dst[4]={out,NULL,NULL,NULL}; int stride[4]={d->w*4,0,0,0};
    if (sws_scale(d->scale,(const uint8_t *const *)f->data,f->linesize,0,d->h,dst,stride)!=d->h) return FR_CODEC;
    return fr_decoder_retire_output(d,pts);
}

#include "x11_image.c"
#include "linux_observation.h"

typedef struct {
    Display *display; Window window,canvas; GC gc;
    int screen,w,h,presenter,invalid,exposed;
    /* Exactly one owned, tightly packed submitted picture, never a decoder
       surface. It survives idle periods, not a window lifetime transition. */
    FrXImageTransfer *front;
    FrXImageTransfer *capture;
    FrXImageStats retired_transfer;
    FrObservationReader *observation;
    int observation_ended;
} FrX11;
static int fr_x11_retire(FrX11 *x) {
    x->invalid=1; x->exposed=0;
    if (x->capture) {
        fr_ximage_stats(x->capture,&x->retired_transfer);
        x->retired_transfer.retained_bytes=0;
        fr_ximage_free(x->capture); x->capture=NULL;
    }
    if (x->front) {
        fr_ximage_stats(x->front,&x->retired_transfer);
        x->retired_transfer.retained_bytes=0;
        fr_ximage_free(x->front); x->front=NULL;
    }
    /* Retire the private presentation connection, not the UI-owned parent.
       Default DestroyAll removes the child even after an UnmapNotify preceded
       destruction. No request is sent to a potentially dead window ID. Capture
       connections may have borrowed DAMAGE state and are never closed here. */
    if ((x->presenter==2 || x->observation_ended) && x->display) {
        if (x->gc) XFreeGC(x->display,x->gc);
        XCloseDisplay(x->display);
        x->display=NULL; x->gc=NULL; x->canvas=0;
    }
    return FR_GEOMETRY;
}
/* Never call this from inside an image submission: retirement owns/frees the
   transfer. Its final-admission callback below only latches reader failure. */
int fr_x11_check_observation(FrX11 *x) {
    if (!x) return FR_INVALID;
    if (x->observation_ended) return FR_OBSERVATION;
    if (x->observation && !fr_observation_check(x->observation)) {
        x->observation_ended=1;
        fr_x11_retire(x);
        return FR_OBSERVATION;
    }
    return FR_OK;
}
int fr_x11_bind_observation(FrX11 *x,uint32_t parent,uint32_t descriptor) {
    if (!x || !x->presenter || x->invalid || x->front || x->observation)
        return FR_INVALID;
    if (!fr_observation_reader_new(parent,descriptor,&x->observation)) {
        x->observation_ended=1;
        fr_x11_retire(x);
        return FR_OBSERVATION;
    }
    return fr_x11_check_observation(x);
}
static int fr_x11_admit_submission(void *reader) {
    return fr_observation_check(reader);
}
/* A catalog owns ONE X connection. Selection transfers that same connection,
   never reopening DISPLAY after the user chose a source. X11 screens are root
   coordinate spaces, not necessarily physical monitors. */
typedef struct { Window root; int w,h,invalid; } FrScreen;
typedef struct { Display *display; int count; FrScreen screens[8]; } FrScreens;
void fr_x11_screens_free(FrScreens *s) {
    if (!s) return;
    if (s->display) XCloseDisplay(s->display);
    free(s);
}
static int screen_visual(Display *d,int screen) {
    Visual *v=DefaultVisual(d,screen);
    return v->class==TrueColor && v->red_mask==0xff0000 &&
        v->green_mask==0xff00 && v->blue_mask==0xff && DefaultDepth(d,screen)==24;
}
int fr_x11_screens_new(const char *display,FrScreens **out,uint32_t *count) {
    if (!out || !count) return FR_INVALID;
    *out=NULL; *count=0;
    FrScreens *s=calloc(1,sizeof(*s)); if (!s) return FR_MEMORY;
    s->display=fr_x11_open_display(display);
    if (!s->display) { free(s); return FR_DISPLAY; }
    s->count=ScreenCount(s->display);
    if (s->count<1 || s->count>8) { fr_x11_screens_free(s); return FR_UNAVAILABLE; }
    for (int i=0;i<s->count;i++) {
        if (!screen_visual(s->display,i)) { fr_x11_screens_free(s); return FR_UNAVAILABLE; }
        FrScreen *e=&s->screens[i]; e->root=RootWindow(s->display,i);
        XSelectInput(s->display,e->root,StructureNotifyMask);
        XWindowAttributes a;
        if (!XGetWindowAttributes(s->display,e->root,&a)) { fr_x11_screens_free(s); return FR_DISPLAY; }
        e->w=a.width; e->h=a.height;
        if (!geometry(e->w,e->h)) { fr_x11_screens_free(s); return FR_GEOMETRY; }
    }
    *count=(uint32_t)s->count; *out=s; return FR_OK;
}
int fr_x11_screen(FrScreens *s,uint32_t index,uint64_t *root,uint32_t *width,uint32_t *height) {
    if (!s || !s->display || !root || !width || !height || index>=(uint32_t)s->count) return FR_INVALID;
    FrScreen *e=&s->screens[index]; XWindowAttributes a; XEvent event;
    if (e->invalid) return FR_GEOMETRY;
    if (!XGetWindowAttributes(s->display,e->root,&a)) return FR_DISPLAY;
    /* A resize-away-and-back is still a changed source generation. */
    if (a.width!=e->w || a.height!=e->h ||
        XCheckTypedWindowEvent(s->display,e->root,ConfigureNotify,&event)) {
        e->invalid=1; return FR_GEOMETRY;
    }
    *root=(uint64_t)e->root; *width=(uint32_t)e->w; *height=(uint32_t)e->h;
    return FR_OK;
}
int fr_x11_screen_select(FrScreens *s,uint32_t index,uint64_t root,uint32_t w,uint32_t h,FrX11 **out) {
    if (!out) return FR_INVALID;
    *out=NULL;
    uint64_t actual_root=0; uint32_t actual_w=0,actual_h=0;
    int code=fr_x11_screen(s,index,&actual_root,&actual_w,&actual_h);
    if (code!=FR_OK) return code;
    if (actual_root!=root || actual_w!=w || actual_h!=h) return FR_GEOMETRY;
    FrX11 *x=calloc(1,sizeof(*x)); if (!x) return FR_MEMORY;
    x->display=s->display; s->display=NULL;
    x->window=(Window)root; x->screen=(int)index; x->w=(int)w; x->h=(int)h;
    *out=x; return FR_OK;
}
static int fr_x11_geometry(FrX11 *x) {
    int observation=fr_x11_check_observation(x);
    if (observation!=FR_OK) return observation;
    if (x->invalid) return FR_GEOMETRY;
    XWindowAttributes a; XEvent event;
    if (x->presenter) {
        /* Both UI parent and private canvas share the original 128-event
           bound. Drain unrelated events too, preserving the idle waiter's
           no-busy-spin contract. This is not freshness or scanout evidence. */
        XSync(x->display,False);
        int count=0;
        while (XEventsQueued(x->display,QueuedAlready)>0) {
            if (++count>128) return fr_x11_retire(x);
            XNextEvent(x->display,&event); /* queue is nonempty; cannot wait */
            Window window=event.xany.window;
            if (window!=x->window && (!x->canvas || window!=x->canvas)) continue;
            if (event.type==DestroyNotify) {
                if (window==x->window) x->window=0; else x->canvas=0;
                return fr_x11_retire(x);
            }
            if (event.type==UnmapNotify ||
                (x->presenter==2 && event.type==ReparentNotify) ||
                (event.type==ConfigureNotify &&
                 (event.xconfigure.width!=x->w || event.xconfigure.height!=x->h ||
                  (window==x->canvas && (event.xconfigure.x || event.xconfigure.y)))))
                return fr_x11_retire(x);
            if (event.type==Expose) x->exposed=1;
        }
    }
    if (!XGetWindowAttributes(x->display,x->window,&a)) return FR_DISPLAY;
    if (a.width!=x->w || a.height!=x->h || (x->presenter && a.map_state!=IsViewable) ||
        (!x->presenter && XCheckTypedWindowEvent(x->display,x->window,ConfigureNotify,&event)))
        return fr_x11_retire(x);
    if (x->canvas) {
        if (!XGetWindowAttributes(x->display,x->canvas,&a)) return FR_DISPLAY;
        if (a.x!=0 || a.y!=0 || a.width!=x->w || a.height!=x->h || a.map_state!=IsViewable)
            return fr_x11_retire(x);
    }
    return fr_x11_check_observation(x);
}
/* Used again after encoding before a pending access unit leaves the worker. */
int fr_x11_validate(FrX11 *x) {
    if (!x) return FR_INVALID;
    if (x->observation_ended) return FR_OBSERVATION;
    if (x->invalid) return FR_GEOMETRY;
    if (!x->display) return FR_INVALID;
    return fr_x11_geometry(x);
}
void fr_x11_free(FrX11 *x) {
    if (!x) return;
    fr_ximage_free(x->capture);
    fr_ximage_free(x->front);
    fr_observation_reader_free(x->observation);
    /* XCloseDisplay's default DestroyAll releases our own window, even when
       UnmapNotify retired us before a queued DestroyNotify could be consumed.
       Do not address a potentially destroyed XID during cleanup. Borrowed UI
       windows belong to a different client and are never destroyed here. */
    if (x->display) { if (x->gc) XFreeGC(x->display,x->gc); XCloseDisplay(x->display); }
    free(x);
}
int fr_x11_new(const char *display,int presenter,int w,int h,FrX11 **out,int *width,int *height) {
    if (!out || !width || !height) return FR_INVALID; *out=NULL;
    FrX11 *x=calloc(1,sizeof(*x)); if (!x) return FR_MEMORY;
    x->display=fr_x11_open_display(display); if (!x->display) { free(x); return FR_DISPLAY; }
    x->screen=DefaultScreen(x->display); x->presenter=presenter;
    Visual *v=DefaultVisual(x->display,x->screen);
    if (v->class!=TrueColor || v->red_mask!=0xff0000 || v->green_mask!=0xff00 || v->blue_mask!=0xff || DefaultDepth(x->display,x->screen)!=24) { fr_x11_free(x); return FR_UNAVAILABLE; }
    if (presenter) {
        if (!geometry(w,h)) { fr_x11_free(x); return FR_GEOMETRY; }
        x->w=w; x->h=h;
        x->window=XCreateSimpleWindow(x->display,RootWindow(x->display,x->screen),0,0,w,h,0,0,0);
        if (!x->window) { fr_x11_free(x); return FR_DISPLAY; }
        XStoreName(x->display,x->window,"FrankenRemote native media verification");
        XSelectInput(x->display,x->window,StructureNotifyMask|ExposureMask);
        XMapWindow(x->display,x->window); x->gc=XCreateGC(x->display,x->window,0,NULL); XSync(x->display,False);
    } else {
        x->window=RootWindow(x->display,x->screen);
        XSelectInput(x->display,x->window,StructureNotifyMask);
        XWindowAttributes a;
        if (!XGetWindowAttributes(x->display,x->window,&a)) { fr_x11_free(x); return FR_DISPLAY; }
        x->w=a.width; x->h=a.height;
        if (!geometry(x->w,x->h)) { fr_x11_free(x); return FR_GEOMETRY; }
    }
    *width=x->w; *height=x->h; *out=x; return FR_OK;
}
/* Attach, but never adopt ownership of, a UI-selected destination. No peer or
   codec chooses it. X11 remains a shared-server trust boundary, not a sandbox. */
int fr_x11_attach(const char *display,uint32_t window,int w,int h,FrX11 **out) {
    if (!out) return FR_INVALID;
    *out=NULL;
    if (!window || !geometry(w,h)) return FR_INVALID;
    FrX11 *x=calloc(1,sizeof(*x)); if (!x) return FR_MEMORY;
    x->presenter=2; x->display=fr_x11_open_display(display);
    if (!x->display) { free(x); return FR_DISPLAY; }
    x->screen=DefaultScreen(x->display); x->window=(Window)window; x->w=w; x->h=h;
    XWindowAttributes a;
    if (!XGetWindowAttributes(x->display,x->window,&a)) { fr_x11_free(x); return FR_DISPLAY; }
    if (x->window==a.root || a.class!=InputOutput || a.depth!=24 ||
        a.visual!=DefaultVisual(x->display,x->screen) || !screen_visual(x->display,x->screen)) {
        fr_x11_free(x); return FR_UNAVAILABLE;
    }
    if (a.width!=w || a.height!=h || a.map_state!=IsViewable) { fr_x11_free(x); return FR_GEOMETRY; }
    XSelectInput(x->display,x->window,StructureNotifyMask|ExposureMask);
    /* Only this connection-owned child carries remote pixels. A hard-killed
       decoder cannot leave them in the UI parent's background/window storage:
       closing its X connection removes the child without an IPC/codec callback.
       One fixed-size child, no extra image, pixmap queue, input masks or focus
       request. The original parent remains the input/viewport target. */
    x->canvas=XCreateSimpleWindow(x->display,x->window,0,0,w,h,0,0,0);
    if (!x->canvas) { fr_x11_free(x); return FR_MEMORY; }
    XSelectInput(x->display,x->canvas,StructureNotifyMask|ExposureMask);
    XSetWindowBackground(x->display,x->window,0);
    XClearWindow(x->display,x->window);
    XMapWindow(x->display,x->canvas);
    x->gc=XCreateGC(x->display,x->canvas,0,NULL);
    XSync(x->display,False);
    int code=fr_x11_geometry(x);
    if (!x->gc || code!=FR_OK) { fr_x11_free(x); return code==FR_OK?FR_DISPLAY:code; }
    *out=x; return FR_OK;
}
int fr_x11_target(FrX11 *x,uint32_t *window) {
    if (!x || !window || x->presenter!=1 || x->window>UINT32_MAX) return FR_INVALID;
    int code=fr_x11_geometry(x); if (code!=FR_OK) return code;
    *window=(uint32_t)x->window; return FR_OK;
}
/* Borrow only the original capture connection/drawable for DAMAGE tracking.
   Presentation destinations never become capture-source witnesses. */
int fr_x11_damage_source(FrX11 *x,Display **display,unsigned long *drawable) {
    if (!x || !display || !drawable || x->presenter) return FR_UNAVAILABLE;
    int result=fr_x11_geometry(x); if (result!=FR_OK) return result;
    *display=x->display; *drawable=x->window; return FR_OK;
}
int fr_x11_capture(FrX11 *x,uint8_t *out,size_t len) {
    if (!x || !out || !bgra_buffer(x->w,x->h,len)) return FR_INVALID;
    int code=fr_x11_geometry(x); if (code!=FR_OK) return code;
    if (x->presenter) {
        /* Preserve explicit local readback/instrumentation. A presentation
           destination never becomes a source-owned capture or SHM witness. */
        XImage *image=XGetImage(x->display,x->window,0,0,x->w,x->h,AllPlanes,ZPixmap);
        if (!image) return FR_DISPLAY;
        code=fr_x11_geometry(x);
        if (code!=FR_OK) { XDestroyImage(image); return code; }
        if (image->bits_per_pixel!=32 || image->byte_order!=LSBFirst ||
            image->bytes_per_line<x->w*4) { XDestroyImage(image); return FR_UNAVAILABLE; }
        for (int y=0;y<x->h;y++)
            memcpy(out+(size_t)y*x->w*4,image->data+(size_t)y*image->bytes_per_line,(size_t)x->w*4);
        for (size_t i=3;i<len;i+=4) out[i]=255;
        XDestroyImage(image); return fr_x11_check_observation(x);
    }
    if (!x->capture) {
        code=fr_ximage_new(x->display,DefaultVisual(x->display,x->screen),24,
                          x->w,x->h,1,&x->capture);
        if (code!=FR_OK) return code;
    }
    code=fr_ximage_capture(x->capture,x->window,0,0,out,len);
    if (code!=FR_OK) return code;
    return fr_x11_geometry(x);
}
void fr_x11_transfer_stats(FrX11 *x,FrXImageStats *out) {
    FrXImageTransfer *transfer=x ? (x->presenter ? x->front : x->capture) : NULL;
    if (x && !transfer && out) *out=x->retired_transfer;
    else fr_ximage_stats(transfer,out);
}
/* Reuse one exact-size image. Decoder setup calls this before seccomp; ordinary
   presenters still allocate lazily. Allocation does not imply a painted frame. */
static int fr_x11_front(FrX11 *x,size_t len) {
    if (x->front) return len==x->front->length ? FR_OK : FR_INVALID;
    if (!bgra_buffer(x->w,x->h,len)) return FR_INVALID;
    int code=fr_ximage_new(x->display,DefaultVisual(x->display,x->screen),24,
                           x->w,x->h,0,&x->front);
    if (code==FR_OK && x->observation)
        fr_ximage_bind_submission_check(x->front,fr_x11_admit_submission,x->observation);
    return code;
}
static int fr_x11_draw_front(FrX11 *x) {
    /* Clear before submission: later expose events remain pending. Never raise
       a borrowed window, or an idle window merely because it needs repaint. */
    x->exposed=0;
    int code=fr_ximage_draw(x->front,x->canvas?x->canvas:x->window,x->gc);
    if (code==FR_OBSERVATION) return fr_x11_check_observation(x);
    if (code!=FR_OK) { fr_x11_retire(x); return code; }
    return fr_x11_geometry(x);
}
int fr_x11_present(FrX11 *x,const uint8_t *bgra,size_t len) {
    if (!x || !x->presenter || !bgra || !bgra_buffer(x->w,x->h,len)) return FR_INVALID;
    int code=fr_x11_geometry(x); if (code!=FR_OK) return code;
    code=fr_x11_front(x,len); if (code!=FR_OK) return code;
    code=fr_ximage_store(x->front,bgra,len); if (code!=FR_OK) return code;
    if (x->presenter==1) XRaiseWindow(x->display,x->window);
    return fr_x11_draw_front(x);
}
/* Cursor-only/local damage never raises the UI window or invents a new frame.
   Exposure needs the whole retained image, even if this turn changed no pixels. */
int fr_x11_present_regions(FrX11 *x,const uint8_t *bgra,size_t len,
                           const uint32_t (*regions)[4],size_t count) {
    if (!x || !x->presenter || !bgra || !bgra_buffer(x->w,x->h,len)) return FR_INVALID;
    int code=fr_x11_geometry(x); if (code!=FR_OK) return code;
    code=fr_ximage_store_regions(x->front,bgra,len,regions,count);
    if (code!=FR_OK) return code;
    if (x->exposed) return fr_x11_draw_front(x);
    code=fr_ximage_draw_regions(x->front,x->canvas?x->canvas:x->window,x->gc,regions,count);
    if (code==FR_OBSERVATION) return fr_x11_check_observation(x);
    if (code!=FR_OK) { fr_x11_retire(x); return code; }
    return fr_x11_geometry(x);
}
int fr_x11_maintain_presentation(FrX11 *x,int *repainted,size_t *retained_bytes) {
    if (!x || !x->presenter || !repainted || !retained_bytes) return FR_INVALID;
    *repainted=0; *retained_bytes=0;
    int code=fr_x11_geometry(x); if (code!=FR_OK) return code;
    if (x->front) *retained_bytes=x->front->length;
    if (!fr_ximage_ready(x->front)) { x->exposed=0; return FR_OK; }
    if (x->exposed) {
        code=fr_x11_draw_front(x); if (code!=FR_OK) return code;
        *repainted=1;
    }
    *retained_bytes=(size_t)x->w*(size_t)x->h*4; return FR_OK;
}

/* Wait only in the media child, with no replacement thread/event queue.
   A bound original observation expires even with a frozen parent and idle X11;
   explicit revocation is independently observed within the bounded poll. */
static int fr_x11_wait_presentation_io(FrX11 *x,int input,short events,int *input_ready) {
    if (!x || !x->presenter || input<0 || !input_ready) return FR_INVALID;
    *input_ready=0;
    int code=fr_x11_check_observation(x); if (code!=FR_OK) return code;
    if (x->invalid) return FR_GEOMETRY;
    if (!x->display || input==ConnectionNumber(x->display)) return FR_INVALID;
    struct pollfd fds[2]={{input,events,0},{ConnectionNumber(x->display),POLLIN,0}};
    int n;
    /* Parent EOF retains priority over native repaint, but never over original
       expiry. Recheck after EINTR so a signal flood cannot renew the wait. */
    for (;;) {
        code=fr_x11_check_observation(x); if (code!=FR_OK) return code;
        n=poll(fds,1,0);
        if (n>=0 || errno!=EINTR) break;
    }
    code=fr_x11_check_observation(x); if (code!=FR_OK) return code;
    if (n<0 || (fds[0].revents&POLLNVAL)) return FR_INVALID;
    if (fds[0].revents&(events|POLLHUP|POLLERR)) { *input_ready=1; return FR_OK; }
    if (x->exposed || XEventsQueued(x->display,QueuedAlready)>0) return FR_OK;
    for (;;) {
        code=fr_x11_check_observation(x); if (code!=FR_OK) return code;
        int timeout=x->observation ? fr_observation_wait_ms(x->observation) : -1;
        if (x->observation && timeout<0) return fr_x11_check_observation(x);
        n=poll(fds,2,timeout);
        code=fr_x11_check_observation(x); if (code!=FR_OK) return code;
        if (n<0 && errno==EINTR) continue;
        if (!n) continue; /* only the authority check, no idle Xlib round trip */
        if (n<0 || (fds[0].revents&POLLNVAL)) return FR_INVALID;
        if (fds[0].revents&(events|POLLHUP|POLLERR)) { *input_ready=1; return FR_OK; }
        if (fds[1].revents&(POLLERR|POLLHUP|POLLNVAL)) return FR_DISPLAY;
        return FR_OK; /* the next bounded maintenance turn consumes native events */
    }
}

int fr_x11_wait_presentation_input(FrX11 *x,int input,int *ready) {
    return fr_x11_wait_presentation_io(x,input,POLLIN,ready);
}
int fr_x11_wait_presentation_output(FrX11 *x,int output,int *ready) {
    return fr_x11_wait_presentation_io(x,output,POLLOUT,ready);
}

/* Borrowed X connection, selected whole-monitor rectangle. This never captures
   an all-monitor bounding framebuffer. Rust revalidates topology on both sides. */
int fr_x11_capture_rectangle(Display *display, Window root, int x, int y,
                             int w, int h, uint8_t *out, size_t len,
                             FrXImageTransfer **capture) {
    if (!capture || !display || !out || !bgra_buffer(w,h,len) || x<0 || y<0) return FR_INVALID;
    XWindowAttributes a;
    if (!XGetWindowAttributes(display,root,&a)) return FR_DISPLAY;
    if ((int64_t)x+w>a.width || (int64_t)y+h>a.height) return FR_GEOMETRY;
    if (a.depth!=24 || a.visual->class!=TrueColor ||
        a.visual->red_mask!=0xff0000 || a.visual->green_mask!=0xff00 ||
        a.visual->blue_mask!=0xff) return FR_UNAVAILABLE;
    if (!*capture) {
        int code=fr_ximage_new(display,a.visual,a.depth,w,h,1,capture);
        if (code!=FR_OK) return code;
    }
    if ((*capture)->display!=display || (*capture)->image->width!=w ||
        (*capture)->image->height!=h) return FR_INVALID;
    return fr_ximage_capture(*capture,root,x,y,out,len);
}

#include "decoder_sandbox.c"
