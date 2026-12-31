package kernel

func JobOf[T any](c *Client, id uint64) *Job[T] {
	return newJob[T](c, id)
}

func SetSystemSocket(path string) (restore func()) {
	previous := systemSocket
	systemSocket = path
	return func() { systemSocket = previous }
}
