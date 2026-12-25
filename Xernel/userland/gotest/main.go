// gotest: the Go runtime and standard library on Xernel (since 0.55).
//
// Built with the Xernel port of the Go toolchain (GOOS=xernel, see
// ports/go) and run by the boot test as an app. Every check prints
// nothing on success; a failure prints a line and the exit code is 1.
// The last line names how many checks passed — xtask requires it.
package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"os"
	"runtime"
	"runtime/pprof"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

var passed, failed int

func check(ok bool, what string) {
	if ok {
		passed++
		return
	}
	failed++
	fmt.Printf("   [gotest] FEHLER: %s\n", what)
}

// Goroutines on several OS threads at once: CPU-bound work that only
// finishes in time because the scheduler spreads it.
func parallel() int64 {
	var sum atomic.Int64
	var wg sync.WaitGroup
	for w := 0; w < 32; w++ {
		wg.Add(1)
		go func(w int) {
			defer wg.Done()
			s := int64(0)
			for i := 0; i < 200000; i++ {
				s += int64(i % (w + 1))
			}
			sum.Add(s)
		}(w)
	}
	wg.Wait()
	return sum.Load()
}

func want() int64 {
	var s int64
	for w := 0; w < 32; w++ {
		for i := 0; i < 200000; i++ {
			s += int64(i % (w + 1))
		}
	}
	return s
}

func depth(n int) int {
	var pad [64]byte
	if n == 0 {
		return int(pad[0])
	}
	return depth(n-1) + 1
}

type point struct {
	X, Y int
	Name string `json:"name"`
}

func main() {
	// Arguments and environment come from Xernel's start block.
	check(len(os.Args) >= 1 && strings.HasSuffix(os.Args[0], ".elf"), "os.Args[0] ist der Image-Name: "+fmt.Sprint(os.Args))

	// Goroutines, channels, select with a timeout.
	ch := make(chan int)
	for i := 1; i <= 10; i++ {
		go func(i int) { ch <- i * i }(i)
	}
	sq := 0
	for i := 0; i < 10; i++ {
		sq += <-ch
	}
	check(sq == 385, "Kanaele: Summe der Quadrate")
	select {
	case <-ch:
		check(false, "select: niemand sendet")
	case <-time.After(10 * time.Millisecond):
		check(true, "")
	}

	// Several threads.
	t0 := time.Now()
	check(parallel() == want(), "32 Goroutinen parallel")
	par := time.Since(t0)
	procs := runtime.GOMAXPROCS(0)
	// The runtime started Xernel threads of its own (THREAD_CREATE).
	threads := pprof.Lookup("threadcreate").Count()
	check(threads >= 2, "mehrere OS-Threads: "+strconv.Itoa(threads))

	// Mutex under contention.
	var mu sync.Mutex
	var wg sync.WaitGroup
	counter := 0
	for i := 0; i < 16; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for j := 0; j < 1000; j++ {
				mu.Lock()
				counter++
				mu.Unlock()
			}
		}()
	}
	wg.Wait()
	check(counter == 16000, "sync.Mutex: 16 x 1000")

	// Timers: sleeping takes at least as long as asked, not wildly longer.
	t1 := time.Now()
	time.Sleep(30 * time.Millisecond)
	slept := time.Since(t1)
	check(slept >= 30*time.Millisecond && slept < 2*time.Second, "time.Sleep(30ms) dauerte "+slept.String())
	tk := time.NewTicker(5 * time.Millisecond)
	for i := 0; i < 3; i++ {
		<-tk.C
	}
	tk.Stop()
	check(time.Now().Year() >= 2024, "Wanduhr: Jahr "+strconv.Itoa(time.Now().Year()))

	// Garbage collection: churn far more than stays alive.
	var keep [][]byte
	for i := 0; i < 2000; i++ {
		b := make([]byte, 32<<10)
		b[0] = byte(i)
		if i%100 == 0 {
			keep = append(keep, b)
		}
	}
	runtime.GC()
	var ms runtime.MemStats
	runtime.ReadMemStats(&ms)
	check(ms.NumGC > 0 && len(keep) == 20 && keep[19][0] == byte(1900%256), "Muellsammler")
	big := make([]int64, 4<<20) // 32 MiB at once
	big[len(big)-1] = 7
	check(big[len(big)-1] == 7, "32 MiB am Stueck")
	big = nil

	// Stack growth.
	check(depth(20000) == 20000, "Stack waechst (Rekursion 20000)")

	// panic/recover, errors.
	func() {
		defer func() {
			r := recover()
			check(r == "absichtlich", "recover")
		}()
		panic("absichtlich")
	}()
	var target *os.PathError
	_, err := os.Open("/data/boots")
	check(err != nil && errors.As(err, &target), "os.Open ohne Dateisystem -> Fehler statt Absturz")

	// Network (0.57.1): Go does not speak to Xernel's net service yet.
	// Until then sockets must fail clearly — Go's fake in-process network
	// let Listen "succeed" with nobody able to connect from outside.
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if ln != nil {
		ln.Close()
	}
	check(ln == nil && errors.Is(err, errors.ErrUnsupported), fmt.Sprintf("net.Listen ohne echte Sockets -> klarer Fehler (%v)", err))
	_, err = net.Dial("tcp", "127.0.0.1:9")
	check(err != nil && errors.Is(err, errors.ErrUnsupported), fmt.Sprintf("net.Dial ohne echte Sockets -> klarer Fehler (%v)", err))

	// Library.
	xs := []int{5, 3, 9, 1}
	sort.Ints(xs)
	check(fmt.Sprint(xs) == "[1 3 5 9]", "sort")
	m := map[string]int{}
	for i := 0; i < 1000; i++ {
		m[strconv.Itoa(i)] = i
	}
	check(len(m) == 1000 && m["999"] == 999, "map")
	js, _ := json.Marshal(point{1, 2, "xernel"})
	var p point
	check(json.Unmarshal(js, &p) == nil && p.Name == "xernel" && string(js) == `{"X":1,"Y":2,"name":"xernel"}`, "encoding/json: "+string(js))
	check(fmt.Sprintf("%.3f|%x|%q", 3.14159, 255, "x") == `3.142|ff|"x"`, "fmt")

	fmt.Printf("   [gotest] Go %s auf %s/%s: GOMAXPROCS %d, %d OS-Threads, 32 Goroutinen in %v, %d GC-Laeufe, Sleep(30ms) %v\n",
		runtime.Version(), runtime.GOOS, runtime.GOARCH, procs, threads, par.Round(time.Millisecond), ms.NumGC, slept.Round(time.Millisecond))
	if failed > 0 {
		fmt.Printf("   [gotest] %d von %d Pruefungen FEHLGESCHLAGEN\n", failed, passed+failed)
		os.Exit(1)
	}
	fmt.Printf("   [gotest] %d/%d Pruefungen bestanden\n", passed, passed+failed)
}
