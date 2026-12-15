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
    // Stays up until it's done: a big map takes a while to draw.
    const working = toast.add({
      title: `Exporting ${name}…`,
      description: 'A large map can take a minute.',
      icon: 'i-lucide-loader-circle',
      duration: 0
    })
    try {
      const png = await api<Blob>('/files/export', { query: { path, scale }, responseType: 'blob' })
      const link = document.createElement('a')
      link.href = URL.createObjectURL(png)
      link.download = name
      // In the page while clicked (Firefox saves nothing otherwise), and the
      // address kept until the save has started.
      document.body.appendChild(link)
      link.click()
      link.remove()
      setTimeout(() => URL.revokeObjectURL(link.href), 60_000)
      toast.add({ title: `Exported ${name}`, icon: 'i-lucide-check' })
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
