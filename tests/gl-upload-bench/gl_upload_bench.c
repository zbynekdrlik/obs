/* obs#163: what one 1080p input's first draw costs OBS's graphics thread, call by call.
 *
 * On strih-snv the first use of a 1080p input in a tick takes ~3.5 ms of CPU, far more than a 4 MB
 * copy should. libobs-opengl uploads each plane like this (gl-texture2d.c): map the texture's pixel
 * buffer with GL_MAP_INVALIDATE_BUFFER_BIT, copy, unmap, glTexImage2D from the buffer. This program
 * does the same calls at 30 ticks a second for four I422 inputs, draws each into a BGRA target as
 * libobs's conversion does, reads two targets back as the NDI senders' ring does, and times each
 * call. Then it does it again with the upload changed in one way at a time.
 *
 * It needs no display, no root and no headers: a GPU, libEGL and a C compiler.
 *
 *   cc -O2 -o gl-upload-bench gl_upload_bench.c -lpthread -ldl && ./gl-upload-bench
 *
 * About a minute and a half. Options: -t <seconds per run> -j <busy threads in the loaded runs> -d <EGL device>
 * -w <ways>: only these, by number (0 = libobs's own ... 6 = no pixel buffer), e.g. -w 056
 *
 * All numbers are the graphics thread's; `wall` and `cpu` in ms for ONE input, p50/p95 over the run. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <emmintrin.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

enum { W = 1920, H = 1080, INPUTS = 4, SENDERS = 2, RING = 3, FRAMES = 6, PLANES = 3, MAX_TICKS = 4000 };
#define TICK_NS 33333333LL

/* ---- the GL and EGL this needs, by hand ---- */
typedef void *P;
#define F(ret, name, ...) static ret (*name)(__VA_ARGS__)
F(P, eglGetProcAddress_, const char *);
F(unsigned, eglQueryDevicesEXT, int, P *, int *);
F(P, eglGetPlatformDisplayEXT, unsigned, P, const int *);
F(unsigned, eglInitialize, P, int *, int *);
F(unsigned, eglBindAPI, unsigned);
F(unsigned, eglChooseConfig, P, const int *, P *, int, int *);
F(P, eglCreateContext, P, P, P, const int *);
F(unsigned, eglMakeCurrent, P, P, P, P);
F(const char *, glGetString, unsigned);
F(unsigned, glGetError, void);
F(void, glGenTextures, int, unsigned *);
F(void, glBindTexture, unsigned, unsigned);
F(void, glActiveTexture, unsigned);
F(void, glTexParameteri, unsigned, unsigned, int);
F(void, glTexImage2D, unsigned, int, int, int, int, int, unsigned, unsigned, const void *);
F(void, glTexSubImage2D, unsigned, int, int, int, int, int, unsigned, unsigned, const void *);
F(void, glGetTexImage, unsigned, int, unsigned, unsigned, void *);
F(void, glPixelStorei, unsigned, int);
F(void, glGenBuffers, int, unsigned *);
F(void, glBindBuffer, unsigned, unsigned);
F(void, glBufferData, unsigned, long, const void *, unsigned);
F(void, glBufferStorage, unsigned, long, const void *, unsigned);
F(void *, glMapBufferRange, unsigned, long, long, unsigned);
F(void *, glMapBuffer, unsigned, unsigned);
F(unsigned char, glUnmapBuffer, unsigned);
F(void, glGenFramebuffers, int, unsigned *);
F(void, glBindFramebuffer, unsigned, unsigned);
F(void, glFramebufferTexture2D, unsigned, unsigned, unsigned, unsigned, int);
F(void, glViewport, int, int, int, int);
F(unsigned, glCreateShader, unsigned);
F(void, glShaderSource, unsigned, int, const char *const *, const int *);
F(void, glCompileShader, unsigned);
F(void, glGetShaderiv, unsigned, unsigned, int *);
F(unsigned, glCreateProgram, void);
F(void, glAttachShader, unsigned, unsigned);
F(void, glLinkProgram, unsigned);
F(void, glGetProgramiv, unsigned, unsigned, int *);
F(void, glUseProgram, unsigned);
F(int, glGetUniformLocation, unsigned, const char *);
F(void, glUniform1i, int, int);
F(void, glGenVertexArrays, int, unsigned *);
F(void, glBindVertexArray, unsigned);
F(void, glDrawArrays, unsigned, int, int);
F(void, glFlush, void);
F(void, glDeleteTextures, int, const unsigned *);
F(void, glDeleteBuffers, int, const unsigned *);
F(void, glDeleteFramebuffers, int, const unsigned *);

#define TEX2D 0x0DE1
#define R8 0x8229
#define RED 0x1903
#define RGBA8 0x8058
#define BGRA 0x80E1
#define UBYTE 0x1401
#define UNPACK 0x88EC
#define PACK 0x88EB

static void die(const char *what)
{
	fprintf(stderr, "gl-upload-bench: %s\n", what);
	exit(1);
}

static P load(const char *name)
{
	P p = eglGetProcAddress_(name);
	if (!p) {
		fprintf(stderr, "gl-upload-bench: no %s\n", name);
		exit(1);
	}
	return p;
}

static int64_t clock_ns(clockid_t id)
{
	struct timespec t;
	clock_gettime(id, &t);
	return t.tv_sec * 1000000000LL + t.tv_nsec;
}

/* ---- the input frames, written by another thread as a decoder does ---- */
static size_t plane_size(int p)
{
	return (size_t)(p ? W / 2 : W) * H;
}
static uint8_t *frame[INPUTS][FRAMES][PLANES];
static volatile int now_tick, stopping;

static void *decoder(void *arg)
{
	int done = 1;
	(void)arg;
	while (!stopping) {
		if (done > now_tick + 2) {
			usleep(500);
			continue;
		}
		for (int i = 0; i < INPUTS; i++)
			for (int p = 0; p < PLANES; p++)
				memset(frame[i][done % FRAMES][p], (done * 7 + i * 31 + p) & 255, plane_size(p));
		done++;
	}
	return NULL;
}

/* A busy codec thread: arithmetic over a buffer that does not fit its cache. */
static void *busy(void *arg)
{
	const size_t n = 8u << 20;
	uint8_t *a = malloc(n), *b = malloc(n);
	(void)arg;
	if (!a || !b)
		die("out of memory");
	memset(a, 1, n);
	memset(b, 2, n);
	while (!stopping) {
		for (size_t i = 0; i < n; i++)
			b[i] = (uint8_t)((a[i] * 5 + b[i] * 3 + 7) >> 2);
		uint8_t *t = a;
		a = b;
		b = t;
	}
	return NULL;
}

/* ---- the upload, in each way ---- */
enum way { NOW, SUBIMAGE, STREAM, PERSISTENT, PERSISTENT_CLIENT, NT_COPY, NO_PBO, WAYS };
static const char *way_name[WAYS] = {
	"now: map-invalidate + glTexImage2D (libobs)",
	"glTexSubImage2D instead",
	"GL_STREAM_DRAW buffer + SubImage",
	"persistent mapped ring + SubImage",
	"persistent ring in client memory + SubImage",
	"now, with a non-temporal (streaming) copy",
	"no pixel buffer: glTexSubImage2D from the frame",
};
enum phase { MAP, COPY, UNMAP, TEXIMAGE, DRAW, STAGE, PHASES };
static const char *phase_name[PHASES] = {"map", "copy", "unmap", "teximage", "draw", "stage"};

static unsigned tex[INPUTS][PLANES], pbo[INPUTS][PLANES][RING], target_tex[INPUTS], target_fbo[INPUTS];
static uint8_t *mapped[INPUTS][PLANES][RING];
static unsigned stage_pbo[SENDERS][RING], program;
static double wall[PHASES + 1][MAX_TICKS], cpu[PHASES + 1][MAX_TICKS];

static void check(const char *what)
{
	unsigned e = glGetError();
	if (e) {
		fprintf(stderr, "gl-upload-bench: %s: GL error 0x%x\n", what, e);
		exit(1);
	}
}

static unsigned shader(unsigned type, const char *src)
{
	int ok = 0;
	unsigned s = glCreateShader(type);
	glShaderSource(s, 1, &src, NULL);
	glCompileShader(s);
	glGetShaderiv(s, 0x8B81, &ok);
	if (!ok)
		die("the shader does not compile");
	return s;
}

static void make_program(void)
{
	int ok = 0;
	unsigned vao;
	program = glCreateProgram();
	glAttachShader(program, shader(0x8B31, "#version 330 core\nout vec2 uv;\nvoid main(){vec2 p=vec2((gl_VertexID<<1)&2,"
					       "gl_VertexID&2);uv=p;gl_Position=vec4(p*2.0-1.0,0.0,1.0);}\n"));
	glAttachShader(program, shader(0x8B30, "#version 330 core\nin vec2 uv;\nout vec4 c;\nuniform sampler2D y,u,v;\nvoid main(){"
					       "float Y=1.164*(texture(y,uv).r-0.0627),U=texture(u,uv).r-0.5,V=texture(v,uv).r-0.5;"
					       "c=vec4(Y+1.793*V,Y-0.213*U-0.533*V,Y+2.112*U,1.0);}\n"));
	glLinkProgram(program);
	glGetProgramiv(program, 0x8B82, &ok);
	if (!ok)
		die("the program does not link");
	glUseProgram(program);
	glUniform1i(glGetUniformLocation(program, "y"), 0);
	glUniform1i(glGetUniformLocation(program, "u"), 1);
	glUniform1i(glGetUniformLocation(program, "v"), 2);
	glGenVertexArrays(1, &vao);
	glBindVertexArray(vao);
}

static void set_filter(void)
{
	glTexParameteri(TEX2D, 0x2801, 0x2601);
	glTexParameteri(TEX2D, 0x2800, 0x2601);
	glTexParameteri(TEX2D, 0x2802, 0x812F);
	glTexParameteri(TEX2D, 0x2803, 0x812F);
	glTexParameteri(TEX2D, 0x813D, 0);
}

/* fresh objects for each run, so one way never inherits another's buffers */
static void make_objects(enum way way)
{
	const int ring = way == PERSISTENT || way == PERSISTENT_CLIENT ? RING : 1;
	glPixelStorei(0x0CF5, 1);
	for (int i = 0; i < INPUTS; i++) {
		glGenTextures(PLANES, tex[i]);
		for (int p = 0; p < PLANES; p++) {
			glBindTexture(TEX2D, tex[i][p]);
			glTexImage2D(TEX2D, 0, R8, p ? W / 2 : W, H, 0, RED, UBYTE, NULL);
			set_filter();
			glGenBuffers(ring, pbo[i][p]);
			for (int r = 0; r < ring; r++) {
				const long size = (long)plane_size(p);
				glBindBuffer(UNPACK, pbo[i][p][r]);
				if (way == PERSISTENT || way == PERSISTENT_CLIENT) {
					const unsigned bits = 0x0002 | 0x0040 | 0x0080; /* write, persistent, coherent */
					glBufferStorage(UNPACK, size, NULL, bits | (way == PERSISTENT_CLIENT ? 0x0200 : 0));
					mapped[i][p][r] = glMapBufferRange(UNPACK, 0, size, bits);
					if (!mapped[i][p][r])
						die("no persistent mapping");
				} else {
					glBufferData(UNPACK, size, NULL, way == STREAM ? 0x88E0 : 0x88E8);
				}
			}
			glBindBuffer(UNPACK, 0);
		}
		glGenTextures(1, &target_tex[i]);
		glBindTexture(TEX2D, target_tex[i]);
		glTexImage2D(TEX2D, 0, RGBA8, W, H, 0, BGRA, UBYTE, NULL);
		set_filter();
		glGenFramebuffers(1, &target_fbo[i]);
		glBindFramebuffer(0x8D40, target_fbo[i]);
		glFramebufferTexture2D(0x8D40, 0x8CE0, TEX2D, target_tex[i], 0);
	}
	for (int s = 0; s < SENDERS; s++) {
		glGenBuffers(RING, stage_pbo[s]);
		for (int r = 0; r < RING; r++) {
			glBindBuffer(PACK, stage_pbo[s][r]);
			glBufferData(PACK, (long)W * H * 4, NULL, 0x88E9);
		}
		glBindBuffer(PACK, 0);
	}
	check("make the objects");
}

static void drop_objects(enum way way)
{
	for (int i = 0; i < INPUTS; i++) {
		glDeleteTextures(PLANES, tex[i]);
		for (int p = 0; p < PLANES; p++)
			glDeleteBuffers(way == PERSISTENT || way == PERSISTENT_CLIENT ? RING : 1, pbo[i][p]);
		glDeleteFramebuffers(1, &target_fbo[i]);
		glDeleteTextures(1, &target_tex[i]);
	}
	for (int s = 0; s < SENDERS; s++)
		glDeleteBuffers(RING, stage_pbo[s]);
	check("drop the objects");
}

struct span {
	int64_t wall, cpu;
};
static struct span span_now(void)
{
	return (struct span){clock_ns(CLOCK_MONOTONIC), clock_ns(CLOCK_THREAD_CPUTIME_ID)};
}
static void add(int phase, int tick, struct span *from)
{
	const struct span to = span_now();
	wall[phase][tick] += (double)(to.wall - from->wall) / 1e6;
	cpu[phase][tick] += (double)(to.cpu - from->cpu) / 1e6;
	*from = to;
}

/* the copy with streaming stores: no read-for-ownership of the destination, no cache pollution */
static void stream_copy(uint8_t *dst, const uint8_t *src, size_t size)
{
	size_t i = 0;
	for (; i + 64 <= size; i += 64) {
		const __m128i a = _mm_loadu_si128((const __m128i *)(src + i)), b = _mm_loadu_si128((const __m128i *)(src + i + 16)),
			      c = _mm_loadu_si128((const __m128i *)(src + i + 32)), d = _mm_loadu_si128((const __m128i *)(src + i + 48));
		_mm_stream_si128((__m128i *)(dst + i), a);
		_mm_stream_si128((__m128i *)(dst + i + 16), b);
		_mm_stream_si128((__m128i *)(dst + i + 32), c);
		_mm_stream_si128((__m128i *)(dst + i + 48), d);
	}
	memcpy(dst + i, src + i, size - i);
	_mm_sfence();
}

static void upload(enum way way, int input, int tick)
{
	for (int p = 0; p < PLANES; p++) {
		const uint8_t *data = frame[input][tick % FRAMES][p];
		const size_t size = plane_size(p);
		const int w = p ? W / 2 : W, slot = way == PERSISTENT || way == PERSISTENT_CLIENT ? tick % RING : 0;
		struct span t = span_now();
		if (way == NO_PBO) {
			glBindTexture(TEX2D, tex[input][p]);
			glTexSubImage2D(TEX2D, 0, 0, 0, w, H, RED, UBYTE, data);
			glBindTexture(TEX2D, 0);
			add(TEXIMAGE, tick, &t);
			continue;
		}
		uint8_t *dst = mapped[input][p][slot];
		glBindBuffer(UNPACK, pbo[input][p][slot]);
		if (way < PERSISTENT || way == NT_COPY) {
			dst = glMapBufferRange(UNPACK, 0, (long)size, 0x0002 | 0x0008); /* write, invalidate buffer */
			if (!dst)
				die("no mapping");
		}
		add(MAP, tick, &t);
		if (way == NT_COPY)
			stream_copy(dst, data, size);
		else
			memcpy(dst, data, size);
		add(COPY, tick, &t);
		if (way < PERSISTENT || way == NT_COPY)
			glUnmapBuffer(UNPACK);
		add(UNMAP, tick, &t);
		glBindTexture(TEX2D, tex[input][p]);
		if (way == NOW || way == NT_COPY)
			glTexImage2D(TEX2D, 0, R8, w, H, 0, RED, UBYTE, NULL);
		else
			glTexSubImage2D(TEX2D, 0, 0, 0, w, H, RED, UBYTE, NULL);
		glBindBuffer(UNPACK, 0);
		glBindTexture(TEX2D, 0);
		add(TEXIMAGE, tick, &t);
	}
}

static int by_value(const void *a, const void *b)
{
	const double x = *(const double *)a, y = *(const double *)b;
	return (x > y) - (x < y);
}
static double pct(const double *v, int n, double q, double scale)
{
	static double s[MAX_TICKS];
	memcpy(s, v, (size_t)n * sizeof *v);
	qsort(s, (size_t)n, sizeof *s, by_value);
	return s[(int)((n - 1) * q)] / scale;
}

static void run(enum way way, int seconds, int busy_threads)
{
	const int ticks = seconds * 30 < MAX_TICKS ? seconds * 30 : MAX_TICKS;
	pthread_t dec, load_thread[64];
	memset(wall, 0, sizeof wall);
	memset(cpu, 0, sizeof cpu);
	now_tick = 0;
	stopping = 0;
	make_objects(way);
	pthread_create(&dec, NULL, decoder, NULL);
	for (int i = 0; i < busy_threads; i++)
		pthread_create(&load_thread[i], NULL, busy, NULL);
	usleep(200000);

	int64_t due = clock_ns(CLOCK_MONOTONIC);
	for (int tick = 0; tick < ticks; tick++) {
		now_tick = tick;
		for (int i = 0; i < INPUTS; i++) {
			upload(way, i, tick);
			struct span t = span_now();
			glBindFramebuffer(0x8D40, target_fbo[i]);
			glViewport(0, 0, W, H);
			for (int p = 0; p < PLANES; p++) {
				glActiveTexture(0x84C0 + (unsigned)p);
				glBindTexture(TEX2D, tex[i][p]);
			}
			glDrawArrays(4, 0, 3);
			glActiveTexture(0x84C0);
			add(DRAW, tick, &t);
		}
		struct span t = span_now();
		for (int s = 0; s < SENDERS; s++) {
			/* the ring maps the slot staged two ticks ago, then stages this tick's target */
			glBindBuffer(PACK, stage_pbo[s][(tick + 1) % RING]);
			if (tick >= RING) {
				if (!glMapBuffer(PACK, 0x88B8))
					die("no stage mapping");
				glUnmapBuffer(PACK);
			}
			glBindBuffer(PACK, stage_pbo[s][tick % RING]);
			glBindTexture(TEX2D, target_tex[s]);
			glGetTexImage(TEX2D, 0, BGRA, UBYTE, NULL);
			glBindTexture(TEX2D, 0);
			glBindBuffer(PACK, 0);
		}
		glFlush();
		add(STAGE, tick, &t);
		due += TICK_NS;
		const struct timespec until = {due / 1000000000LL, due % 1000000000LL};
		clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &until, NULL);
	}
	check("the run");
	stopping = 1;
	pthread_join(dec, NULL);
	for (int i = 0; i < busy_threads; i++)
		pthread_join(load_thread[i], NULL);

	drop_objects(way);

	for (int t = 0; t < ticks; t++)
		for (int p = 0; p < PHASES; p++) {
			wall[PHASES][t] += wall[p][t];
			cpu[PHASES][t] += cpu[p][t];
		}
	printf("%s, %d busy threads\n ", way_name[way], busy_threads);
	for (int p = 0; p < PHASES; p++)
		printf(" %s %.2f/%.2f (cpu %.2f)", phase_name[p], pct(wall[p], ticks, .5, INPUTS), pct(wall[p], ticks, .95, INPUTS),
		       pct(cpu[p], ticks, .5, INPUTS));
	printf("\n  ONE INPUT p50 %.2f ms p95 %.2f ms cpu %.2f ms | the whole tick p50 %.2f ms p95 %.2f ms\n",
	       pct(wall[PHASES], ticks, .5, INPUTS), pct(wall[PHASES], ticks, .95, INPUTS), pct(cpu[PHASES], ticks, .5, INPUTS),
	       pct(wall[PHASES], ticks, .5, 1), pct(wall[PHASES], ticks, .95, 1));
	fflush(stdout);
}

static void open_gl(int wanted)
{
	P egl = dlopen("libEGL.so.1", RTLD_NOW | RTLD_GLOBAL), devices[16], dpy = NULL, config = NULL, ctx;
	int n = 0, configs = 0;
	const int config_attr[] = {0x3040, 0x0008, 0x3033, 0x0001, 0x3038}; /* OpenGL, pbuffer */
	const int ctx_attr[] = {0x3098, 3, 0x30FB, 3, 0x30FD, 1, 0x3038};   /* 3.3 core */
	if (!egl)
		die("no libEGL.so.1");
	*(P *)&eglGetProcAddress_ = dlsym(egl, "eglGetProcAddress");
	if (!eglGetProcAddress_)
		die("no eglGetProcAddress");
#define L(name) *(P *)&name = load(#name)
	L(eglQueryDevicesEXT), L(eglGetPlatformDisplayEXT), L(eglInitialize), L(eglBindAPI), L(eglChooseConfig);
	L(eglCreateContext), L(eglMakeCurrent), L(glGetString);
	if (!eglQueryDevicesEXT(16, devices, &n) || !n)
		die("no EGL device");
	for (int d = wanted < 0 ? 0 : wanted; d < n; d++) {
		dpy = eglGetPlatformDisplayEXT(0x313F, devices[d], NULL);
		if (dpy && eglInitialize(dpy, NULL, NULL) && eglBindAPI(0x30A2) &&
		    eglChooseConfig(dpy, config_attr, &config, 1, &configs) && configs &&
		    (ctx = eglCreateContext(dpy, config, NULL, ctx_attr)) && eglMakeCurrent(dpy, NULL, NULL, ctx)) {
			const char *vendor = glGetString(0x1F00);
			printf("EGL device %d of %d: %s | %s | %s\n", d, n, vendor, glGetString(0x1F01), glGetString(0x1F02));
			if (wanted >= 0 || strstr(vendor, "NVIDIA"))
				goto found;
			eglMakeCurrent(dpy, NULL, NULL, NULL);
		}
		if (wanted >= 0)
			break;
	}
	die("no NVIDIA EGL device (-d <n> takes another one)");
found:
	L(glGetError), L(glGenTextures), L(glBindTexture), L(glActiveTexture), L(glTexParameteri), L(glTexImage2D);
	L(glTexSubImage2D), L(glGetTexImage), L(glPixelStorei), L(glGenBuffers), L(glBindBuffer), L(glBufferData);
	L(glBufferStorage), L(glMapBufferRange), L(glMapBuffer), L(glUnmapBuffer), L(glGenFramebuffers);
	L(glBindFramebuffer), L(glFramebufferTexture2D), L(glViewport), L(glCreateShader), L(glShaderSource);
	L(glCompileShader), L(glGetShaderiv), L(glCreateProgram), L(glAttachShader), L(glLinkProgram);
	L(glGetProgramiv), L(glUseProgram), L(glGetUniformLocation), L(glUniform1i), L(glGenVertexArrays);
	L(glBindVertexArray), L(glDrawArrays), L(glFlush), L(glDeleteTextures), L(glDeleteBuffers), L(glDeleteFramebuffers);
}

int main(int argc, char **argv)
{
	int seconds = 4, busy_threads = 10, device = -1, c;
	const char *ways = NULL;
	while ((c = getopt(argc, argv, "t:j:d:w:")) != -1) {
		if (c == 't')
			seconds = atoi(optarg);
		else if (c == 'j')
			busy_threads = atoi(optarg);
		else if (c == 'd')
			device = atoi(optarg);
		else if (c == 'w')
			ways = optarg;
		else
			return 2;
	}
	if (seconds < 1 || busy_threads < 0 || busy_threads > 64)
		die("-t from 1, -j 0 to 64");
	setvbuf(stdout, NULL, _IOLBF, 0);
	open_gl(device);
	for (int i = 0; i < INPUTS; i++)
		for (int f = 0; f < FRAMES; f++)
			for (int p = 0; p < PLANES; p++) {
				frame[i][f][p] = malloc(plane_size(p));
				if (!frame[i][f][p])
					die("out of memory");
				memset(frame[i][f][p], 128, plane_size(p));
			}
	make_program();
	printf("ms per input, wall p50/p95 (cpu p50); %d inputs %dx%d I422, 30 ticks/s, %d s per run\n", INPUTS, W, H, seconds);
	for (int loaded = 0; loaded < 2; loaded++)
		for (int way = 0; way < WAYS; way++)
			if (!ways || strchr(ways, '0' + way))
				run((enum way)way, seconds, loaded ? busy_threads : 0);
	return 0;
}
