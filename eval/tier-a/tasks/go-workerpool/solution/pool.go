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

	results := make([]int, len(jobs))
	var wg sync.WaitGroup
	sem := make(chan struct{}, workers)

	for i, job := range jobs {
		wg.Add(1)
		sem <- struct{}{}
		go func(i, job int) {
			defer wg.Done()
			defer func() { <-sem }()
			results[i] = fn(job)
		}(i, job)
	}

	wg.Wait()
	return results
}
