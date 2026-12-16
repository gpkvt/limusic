// Keep pending feedback active until the actual command settles, including rejection.
export async function withPending<T>(hold: () => () => void, command: () => Promise<T>): Promise<T> {
	const release = hold();
	try {
		return await command();
	} finally {
		release();
	}
}
