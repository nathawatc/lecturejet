#include "common.h"

#include <libavutil/log.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdio.h>

static pthread_mutex_t lj_log_mu = PTHREAD_MUTEX_INITIALIZER;
static LJLogCallback lj_log_cb = NULL;
static int lj_log_print_prefix = 1;

static void lj_av_log_handler(void *ptr, int level, const char *fmt, va_list vl)
{
	if (level > av_log_get_level())
		return;
	pthread_mutex_lock(&lj_log_mu);
	LJLogCallback cb = lj_log_cb;
	if (!cb) {
		pthread_mutex_unlock(&lj_log_mu);
		av_log_default_callback(ptr, level, fmt, vl);
		return;
	}
	char line[1024];
	int ret = av_log_format_line2(ptr, level, fmt, vl, line, sizeof(line), &lj_log_print_prefix);
	pthread_mutex_unlock(&lj_log_mu);
	if (ret > 0 && line[0] != '\0')
		cb(line);
}

void lj_set_log_level(int verbose)
{
	av_log_set_level(verbose ? AV_LOG_INFO : AV_LOG_ERROR);
}

void lj_set_log_callback(LJLogCallback callback)
{
	pthread_mutex_lock(&lj_log_mu);
	lj_log_cb = callback;
	lj_log_print_prefix = 1;
	av_log_set_callback(callback ? lj_av_log_handler : av_log_default_callback);
	pthread_mutex_unlock(&lj_log_mu);
}

void lj_error(char *error, size_t error_size, const char *format, ...)
{
	if (!error || error_size == 0)
		return;
	va_list args;
	va_start(args, format);
	vsnprintf(error, error_size, format, args);
	va_end(args);
	error[error_size - 1] = '\0';
}

void lj_fferror(char *error, size_t error_size, const char *operation, int code)
{
	char detail[AV_ERROR_MAX_STRING_SIZE];
	av_strerror(code, detail, sizeof(detail));
	lj_error(error, error_size, "%s: %s", operation, detail);
}

void lj_report_failure(char *error, size_t error_size, const char *detail,
	const LJCancelToken *cancel, const char *operation, int code)
{
	if (lj_cancel_requested(cancel))
		lj_error(error, error_size, "operation cancelled");
	else if (detail && detail[0])
		lj_error(error, error_size, "%s", detail);
	else
		lj_fferror(error, error_size, operation, code);
}
