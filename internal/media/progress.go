//go:build cgo && linux

package media

/*
#include <stdint.h>

void lj_enable_go_log(int enabled);
*/
import "C"

import "sync"

var (
	renderProgressMu sync.RWMutex
	renderProgress   func(int)
	renderCallMu     sync.Mutex
	logHandlerMu     sync.RWMutex
	logHandler       func(string)
)

func setRenderProgress(progress func(int)) {
	renderProgressMu.Lock()
	renderProgress = progress
	renderProgressMu.Unlock()
}

//export lecturejetProgress
func lecturejetProgress(permille C.int) {
	renderProgressMu.RLock()
	progress := renderProgress
	renderProgressMu.RUnlock()
	if progress != nil {
		progress(int(permille))
	}
}

func SetLogHandler(handler func(string)) {
	logHandlerMu.Lock()
	logHandler = handler
	logHandlerMu.Unlock()
	if handler != nil {
		C.lj_enable_go_log(1)
	} else {
		C.lj_enable_go_log(0)
	}
}

//export lecturejetLog
func lecturejetLog(line *C.char) {
	logHandlerMu.RLock()
	handler := logHandler
	logHandlerMu.RUnlock()
	if handler != nil {
		handler(C.GoString(line))
	}
}

func withRenderCall(call func()) {
	renderCallMu.Lock()
	defer renderCallMu.Unlock()
	call()
}
