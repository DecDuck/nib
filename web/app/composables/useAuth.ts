import type { LoginResponse, User } from './api'

export function useAuth() {
  const token = useToken()
  const user = useState<User | null>('user', () => null)
  const api = useApi()

  async function login(email: string, password: string) {
    const res = await api<LoginResponse>('/auth/login', {
      method: 'POST',
      body: { email, password, label: 'web' }
    })
    token.value = res.token
    user.value = res.user
  }

  async function logout() {
    // Revoke the token on the server; forget it here whatever happens.
    await api('/auth/logout', { method: 'POST' }).catch(() => {})
    token.value = null
    user.value = null
    await navigateTo('/login')
  }

  /** Load the signed-in user from the token, if there is one. */
  async function fetchUser() {
    if (!token.value) {
      return null
    }
    user.value = await api<User>('/me').catch(() => null)
    return user.value
  }

  const isAdmin = computed(() => user.value?.role === 'admin')

  return { token, user, isAdmin, login, logout, fetchUser }
}
