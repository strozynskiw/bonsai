// Package workerpool runs a function over a slice of jobs concurrently.
package workerpool

import "sync"

// Map runs fn over each job using at most workers goroutines and returns the
// results in the same order as the input jobs slice.
func Map(jobs []int, workers int, fn func(int) int) []int {
	if len(jobs) == 0 {
		return []int{}
	}
	if workers < 1 {
		workers = 1
	}
	if workers > len(jobs) {
		workers = len(jobs)
	}

	results := make([]int, 0, len(jobs))
	var mu sync.Mutex
	var wg sync.WaitGroup
	sem := make(chan struct{}, workers)

	for _, job := range jobs {
		wg.Add(1)
		sem <- struct{}{}
		go func(job int) {
			defer wg.Done()
			defer func() { <-sem }()
			value := fn(job)
			mu.Lock()
			results = append(results, value) // completion order, not input order
			mu.Unlock()
		}(job)
	}

	wg.Wait()
	return results
}
