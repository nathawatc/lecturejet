#if defined(__has_include)
#if __has_include("_cgo_export.h")
#include "_cgo_export.h"
#endif
#endif

extern void lecturejetProgress(int permille);
extern void lecturejetLog(char *line);

#include "../../native/lecturejet.c"

void lj_go_progress(int permille)
{
	lecturejetProgress(permille);
}

void lj_go_log(const char *line)
{
	lecturejetLog((char *)line);
}

void lj_enable_go_log(int enabled)
{
	lj_set_log_callback(enabled ? lj_go_log : NULL);
}
