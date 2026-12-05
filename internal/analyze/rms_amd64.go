//go:build amd64

package analyze

import "golang.org/x/sys/cpu"

func sumSquaresAVX2(samples []float32) float64

var (
	cpuHasAVX2 = cpu.X86.HasAVX2
	cpuHasFMA  = cpu.X86.HasFMA
)

func sumSquares(samples []float32) float64 {
	if cpuHasAVX2 && cpuHasFMA && len(samples) >= 8 {
		return sumSquaresAVX2(samples)
	}
	return sumSquaresGeneric(samples)
}
