import type { User } from './api'

/**
 * The signed-in user. The session itself is an httpOnly cookie that
 * nib-server sets (`POST /api/session`) and page scripts never see, so the
 * only sign of it here is `/me` answering.
 */
export function useAuth() {
  const user = useState<User | null>('user', () => null)
  const api = useApi()

  async function login(email: string, password: string) {
    user.value = await api<User>('/session', { method: 'POST', body: { email, password } })
  }

  async function logout() {
    // Revoke the session and clear the cookie; forget the user here whatever happens.
    await api('/session', { method: 'DELETE' }).catch(() => {})
    user.value = null
    await navigateTo('/login')
  }

  /** Load the signed-in user, if the cookie still signs someone in. */
  async function fetchUser() {
    user.value = await api<User>('/me').catch(() => null)
    return user.value
  }

  const isAdmin = computed(() => user.value?.role === 'admin')

  return { user, isAdmin, login, logout, fetchUser }
}
