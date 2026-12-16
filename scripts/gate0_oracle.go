//go:build ignore

// Run with go run scripts/gate0_oracle.go PATH, outside the timed runs.
package main

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"os"

	"codeberg.org/nathawat/lecturejet/internal/analyze"
	"codeberg.org/nathawat/lecturejet/internal/audio"
	"codeberg.org/nathawat/lecturejet/internal/config"
	"codeberg.org/nathawat/lecturejet/internal/media"
	"codeberg.org/nathawat/lecturejet/internal/timeline"
)

const rate = 48000
const window = 480

type result struct {
	Removed int64      `json:"removed"`
	Cuts    [][2]int64 `json:"cuts"`
}

func finish(d *analyze.Detector, samples int64) result {
	r := result{Cuts: make([][2]int64, 0)}
	for _, cut := range d.Finish(samples) {
		// TimeForSamples floors to ns; ceiling recovers the original sample.
		start := timeline.SampleIndexAtOrAfter(cut.Start, rate)
		end := timeline.SampleIndexAtOrAfter(cut.End, rate)
		r.Cuts = append(r.Cuts, [2]int64{start, end})
		r.Removed += end - start
	}
	return r
}

func run(path string, listening bool) error {
	cfg := config.Default()
	if cfg.AnalysisSampleRate() != rate || cfg.Silence.WindowMS != 10 || cfg.Noise.Enabled {
		return fmt.Errorf("expected 48 kHz, 10 ms windows and RNNoise off")
	}
	var model *audio.ModelHandle
	if listening {
		var err error
		model, err = audio.OpenEmbeddedModel()
		if err != nil {
			return err
		}
		defer model.Close()
		cfg.Noise.Enabled = true
	}
	decoder, err := media.OpenAudio(context.Background(), path, 1, listening, cfg.NoiseStrength(), model.Path())
	if err != nil {
		return err
	}
	defer decoder.Close()
	global, err := analyze.NewDetector(cfg.Silence, rate)
	if err != nil {
		return err
	}
	original, err := analyze.NewDetector(cfg.Silence, rate)
	if err != nil {
		return err
	}
	consume := func(d *analyze.Detector, pcm []float32, start int64) {
		metrics := analyze.Windows(pcm, rate, cfg.Silence.WindowMS)
		for i := range metrics {
			metrics[i].StartSample += start
		}
		d.Consume(metrics)
	}

	// Keep the CLI's read size even when a partial global window is pending.
	buf := make([]float32, 8192+window)
	var pending int
	var samples int64
	for {
		n, start, err := decoder.Read(buf[pending : pending+8192])
		if err != nil {
			return err
		}
		if n == 0 {
			break
		}
		if start != samples {
			return fmt.Errorf("non-contiguous decoder offset %d, expected %d", start, samples)
		}
		if listening {
			if err := binary.Write(os.Stdout, binary.LittleEndian, buf[pending:pending+n]); err != nil {
				return err
			}
		}
		consume(original, buf[pending:pending+n], start)
		full := (pending + n) / window * window
		consume(global, buf[:full], start-int64(pending))
		pending = copy(buf, buf[full:pending+n])
		samples += int64(n)
	}
	if samples == 0 {
		return fmt.Errorf("no decoded samples")
	}
	consume(global, buf[:pending], samples-int64(pending))
	output := os.Stdout
	if listening {
		output = os.Stderr
	}
	return json.NewEncoder(output).Encode(map[string]any{
		"samples": samples, "silence": cfg.Silence,
		"global": finish(global, samples), "original": finish(original, samples),
	})
}

func main() {
	listening := len(os.Args) == 3 && os.Args[2] == "--listen"
	if len(os.Args) != 2 && !listening {
		fmt.Fprintln(os.Stderr, "usage: gate0_oracle PATH [--listen] (RNNoise f32le on stdout, cuts on stderr)")
		os.Exit(2)
	}
	if err := run(os.Args[1], listening); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
