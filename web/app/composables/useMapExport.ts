/** The scales a map is exported at (`EXPORT_SCALES` in nib-server's previews.rs). */
export const MAP_SCALES = [
  { scale: 1, label: '1x, as on the tablet' },
  { scale: 2, label: '2x' },
  { scale: 4, label: '4x, for print' }
] as const

/**
 * Export a whole map as a PNG (`GET /api/files/export`) and save it. Fetched
 * rather than navigated to, so a map too big to export says so in a toast.
 * Call it in setup.
 */
export function useMapExport() {
  const api = useApi()
  const toast = useToast()
  return async (path: string, scale: number) => {
    const name = `${path.slice(path.lastIndexOf('/') + 1).replace(/\.map$/i, '')}.png`
    const working = toast.add({ title: `Exporting ${name}…`, icon: 'i-lucide-loader-circle' })
    try {
      const png = await api<Blob>('/files/export', { query: { path, scale }, responseType: 'blob' })
      const link = document.createElement('a')
      link.href = URL.createObjectURL(png)
      link.download = name
      link.click()
      URL.revokeObjectURL(link.href)
    } catch (err) {
      // The error's body came back as a blob too.
      const data = (err as { data?: unknown }).data
      const message = data instanceof Blob ? (JSON.parse(await data.text() || '{}') as { message?: string }).message : undefined
      toast.add({ title: message ?? errorMessage(err, `${name} couldn't be exported.`), color: 'error', icon: 'i-lucide-circle-alert' })
    } finally {
      toast.remove(working.id)
    }
  }
}
